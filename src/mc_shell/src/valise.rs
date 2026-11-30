//! Валіза вікна (doc/SPEC-zmc.md §30 розділи 10–13): Pult читає валізу
//! (тут чи на машині поінтера), розпаковує її в таборі й запаковує назад
//! наслідки дій людини цієї сесії — історії, hotlist, меню, точку
//! повернення. Без валізи все це живе в пам'яті, доки живе сесія (P-12.5).

use crate::valise_origin::Origin;
use mc_valise::store::Store;
use mc_session::valise::Event;
use mc_valise::{History, Place, ReturnPoint, ValiseConf, files};
use mc_vfs::VfsPath;

use super::*;

/// Валіза, відкрита у вікні.
pub(crate) struct ValiseState {
    pub(crate) name: String,
    pub(crate) id: String,
    /// Валіза на диску цієї машини: сама валіза чи кеш поінтера (VL-6.2).
    pub(crate) store: Store,
    /// Машина валізи за поінтером: хости табору розв'язує вона (P-9.2).
    pub(crate) machine: Option<String>,
    /// Оригінал валізи за поінтером: туди кеш зберігає `ValiseSave` (VL-6.3).
    pub(crate) origin: Option<Origin>,
    /// Меню валізи (`menu`), якщо воно є.
    pub(crate) menu: Option<String>,
    /// Точка повернення, що чекає першої сесії.
    restore: Option<ReturnPoint>,
    /// Останні каталоги історій панелей, які вже у валізі.
    saved_dirs: [Option<String>; 2],
    /// Черга записів у валізу: читання-зміна-запис файла йде лише після
    /// попереднього запису (валіза за поінтером — окремі команди SSH, і
    /// паралельні задачі губили б одна одній зміни), вихід чекає її кінця.
    writes: std::rc::Rc<futures::lock::Mutex<()>>,
}

impl ValiseState {
    /// Вхід у чергу записів валізи.
    pub(crate) fn queue(&self) -> std::rc::Rc<futures::lock::Mutex<()>> {
        self.writes.clone()
    }
}

/// Валіза, прочитана до переходу (TS-10.1): стан, табір з її `valise.conf`
/// і те, що вікно застосує на вході.
pub(crate) struct OpenedValise {
    pub(crate) state: ValiseState,
    conf_camp: String,
    hotlist: Vec<u8>,
    history: History,
    projects: Vec<u8>,
}

impl OpenedValise {
    fn new(name: String, machine: Option<String>, store: Store, origin: Option<Origin>, loaded: Loaded) -> Self {
        let history = History::parse(&String::from_utf8_lossy(loaded.history.as_deref().unwrap_or_default()));
        let saved_dirs = [History::DIR_LEFT, History::DIR_RIGHT].map(|field| history.get(field).last().cloned());
        let state = ValiseState {
            name,
            id: loaded.conf.id,
            store,
            machine,
            origin,
            menu: loaded.menu.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
            restore: loaded.ret.map(|bytes| ReturnPoint::parse(&String::from_utf8_lossy(&bytes))),
            saved_dirs,
            writes: Default::default(),
        };
        Self { state, conf_camp: loaded.conf.camp, hotlist: loaded.hotlist.unwrap_or_default(), history, projects: loaded.projects.unwrap_or_default() }
    }

    /// Default camp валізи; адреса, що не розбирається, — валіза не
    /// відкривається (EN-6.2).
    pub(crate) fn camp(&self) -> Result<crate::camp::Camp, String> {
        crate::camp::Camp::of(self.state.machine.as_deref(), &self.conf_camp)
    }
}

/// Що прочитано з валізи при відкритті.
struct Loaded {
    conf: ValiseConf,
    hotlist: Option<Vec<u8>>,
    menu: Option<Vec<u8>>,
    history: Option<Vec<u8>>,
    ret: Option<Vec<u8>>,
    projects: Option<Vec<u8>>,
}

async fn load(store: &Store) -> Result<Loaded, String> {
    let conf = store
        .read(files::VALISE_CONF)?
        .and_then(|bytes| ValiseConf::parse(&String::from_utf8_lossy(&bytes)))
        .ok_or_else(|| "The valise has no valid valise.conf".to_string())?;
    Ok(Loaded {
        conf,
        hotlist: store.read(files::HOTLIST)?,
        menu: store.read(files::MENU)?,
        history: store.read(files::HISTORY)?,
        ret: match store.read(files::LEFTOFF)? {
            Some(bytes) => Some(bytes),
            None => store.read(files::OLD_LEFTOFF)?,
        },
        projects: store.read(mc_valise::agents::PROJECTS)?,
    })
}

fn format_name(format: mc_panel::ListFormat) -> &'static str {
    match format {
        mc_panel::ListFormat::Full => "full",
        mc_panel::ListFormat::Brief => "brief",
        mc_panel::ListFormat::Long => "long",
        mc_panel::ListFormat::User => "user",
    }
}

fn sort_name(field: mc_panel::SortField) -> &'static str {
    match field {
        mc_panel::SortField::Name => "name",
        mc_panel::SortField::Extension => "extension",
        mc_panel::SortField::Size => "size",
        mc_panel::SortField::MTime => "mtime",
        mc_panel::SortField::Unsorted => "unsorted",
        mc_panel::SortField::Version => "version",
        mc_panel::SortField::ATime => "atime",
        mc_panel::SortField::CTime => "ctime",
        mc_panel::SortField::Inode => "inode",
    }
}

fn mode_name(mode: crate::navigation::PanelMode) -> &'static str {
    match mode {
        crate::navigation::PanelMode::Listing => "listing",
        crate::navigation::PanelMode::Info => "info",
        crate::navigation::PanelMode::QuickView => "quickview",
    }
}

/// Як сесія вікна почалась (`session_started`).
pub(crate) enum Start {
    /// Нова сесія: каталоги панелей, якщо їх не несе переїзд і не дає валіза.
    Opened { dirs: [VfsPath; 2] },
    /// Підхоплена: точка повернення сесії, без неї — каталоги.
    PickedUp { dirs: [VfsPath; 2], return_point: String },
}

impl McShell {
    /// Список валіз — на диск; помилка доходить до людини (OP-8.2), а не
    /// губиться.
    pub(crate) fn save_valise_list(&mut self, list: &mc_valise::ValiseList, cx: &mut Context<Self>) {
        if let Err(err) = list.save() {
            self.notice(format!("Cannot save the valise list\n{err}"), cx);
        }
    }

    /// Перший запуск (P-13.1): валіза `name` у її default camp, без валізи —
    /// локальний табір. Валіза читається до входу (TS-10.1); не вдалося —
    /// повідомлення, а поінтер у списку позначається мертвим.
    pub fn open_valise(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        let Some(name) = name else {
            let destination = crate::link::Destination { camp: crate::camp::Camp::Pult, valise: crate::link::NewValise::Replace(None), take: mc_session::Take::New, pending: Default::default() };
            self.enter_camp(destination, crate::link::Leave::Gone, cx);
            return;
        };
        self.read_valise(name, |this, opened, cx| match opened.camp() {
            Ok(camp) => {
                let destination = crate::link::Destination { camp, valise: crate::link::NewValise::Replace(Some(Box::new(opened))), take: mc_session::Take::New, pending: Default::default() };
                this.enter_camp(destination, crate::link::Leave::Gone, cx);
            }
            Err(err) => {
                let name = opened.state.name.clone();
                this.valise_failed(&name, format!("Cannot open valise {name}\n{err}"), cx);
            }
        }, |_, _| {}, cx);
    }

    /// Читає валізу `name` (тут чи на машині поінтера) і з готовою кличе
    /// `then` — до будь-якого переходу (TS-10.1): не вдалося — вікно
    /// лишається, де було, з повідомленням. `failed` — після збою чи Esc на
    /// заглушці: вибір зі списку на старті повертає список (EK-7.2).
    pub(crate) fn read_valise(
        &mut self,
        name: String,
        then: impl FnOnce(&mut Self, OpenedValise, &mut Context<Self>) + 'static,
        failed: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) {
        let place = match mc_valise::locate(&name) {
            Ok(place) => place,
            Err(err) => {
                self.valise_failed(&name, err, cx);
                failed(self, cx);
                return;
            }
        };
        let asker = self.asker_client(cx);
        let text = format!("Opening valise {name}");
        let reading = async move {
            // Поінтер — копією оригіналу в кеші (VL-6.1).
            let opened = match &place {
                Place::Local(dir) => Ok((Store::local(dir.clone()), None)),
                Place::Remote { machine, name } => match Origin::open(machine, name, false, asker).await {
                    Ok(origin) => {
                        let cache = Store::cache(machine, name);
                        origin.fetch(&cache).await.map(|()| (cache, Some(origin)))
                    }
                    Err(err) => Err(err),
                },
            };
            let loaded = match opened {
                Ok((store, origin)) => load(&store).await.map(|loaded| (store, origin, loaded)),
                Err(err) => Err(err),
            };
            (place, loaded)
        };
        // Esc на заглушці (SO-1.8): читання кидається разом із нею — з'єднання
        // з оригіналом і звантаження зупиняються; кеш поінтера лишається
        // старим (його заміняє лише повний архів, `Store::replace_with`),
        // валіза не позначається мертвою; вікно — на попередній.
        // Продовження вікна не потребує: на старті вікна ще нема (`startup`);
        // кому воно треба — бере `with_window`.
        self.wait_for(None, text, reading, failed, move |this, (place, loaded), cx| {
            let machine = match &place {
                Place::Remote { machine, .. } => Some(machine.clone()),
                Place::Local(_) => None,
            };
            match loaded {
                Ok((store, origin, loaded)) => then(this, OpenedValise::new(name, machine, store, origin, loaded), cx),
                Err(err) => {
                    this.valise_failed(&name, format!("Cannot open valise {name}\n{err}"), cx);
                    failed(this, cx);
                }
            }
            cx.notify();
        }, cx);
    }

    pub(crate) fn valise_failed(&mut self, name: &str, message: String, cx: &mut Context<Self>) {
        let mut list = mc_valise::ValiseList::load();
        list.mark_dead(name);
        self.save_valise_list(&list, cx);
        self.modals.error(message);
        cx.notify();
    }

    /// Валіза нового табору — у вікно (TS-10.2, крок 5): hotlist, історії,
    /// projects і сама валіза; `None` — вікно без валізи.
    pub(crate) fn apply_valise(&mut self, opened: Option<OpenedValise>, cx: &mut Context<Self>) {
        let Some(opened) = opened else {
            self.valise = None;
            self.projects.clear();
            self.project = None;
            self.field_histories = Default::default();
            self.apply_hotlist(&[]);
            return;
        };
        let OpenedValise { state, conf_camp: _, hotlist, history, projects } = opened;
        let mut list = mc_valise::ValiseList::load();
        list.opened(&state.name);
        self.save_valise_list(&list, cx);
        self.projects = mc_valise::agents::parse_projects(&String::from_utf8_lossy(&projects));
        self.apply_hotlist(&hotlist);
        for (side, field) in [(Side::Left, History::DIR_LEFT), (Side::Right, History::DIR_RIGHT)] {
            let dirs = history.get(field).iter().filter_map(|dir| VfsPath::parse(dir)).collect();
            self.list_mut(side).set_history(dirs);
        }
        self.camp_history = history.get(History::MOVE_CAMP);
        self.field_histories = history;
        self.valise = Some(state);
    }

    /// `ValiseSave` (VL-6.3): кеш валізи за поінтером — в оригінал; лише
    /// цією командою.
    pub(crate) fn valise_save(&mut self, _: &ValiseSave, _w: &mut gpui::Window, cx: &mut Context<Self>) {
        let Some(valise) = self.valise.as_ref() else {
            self.modals.message("Valise", "There is no valise in this window");
            cx.notify();
            return;
        };
        let Some(origin) = valise.origin.clone() else {
            self.modals.message("Valise", "The valise is local: it is saved as you go");
            cx.notify();
            return;
        };
        let (name, host, queue) = (valise.name.clone(), valise.machine.clone().unwrap_or_default(), valise.queue());
        let cache = valise.store.clone();
        cx.spawn(async move |this, cx| {
            // Після записів, що ще в черзі: у кеші — усе, що є.
            let _turn = queue.lock().await;
            let saved = origin.save(&cache).await;
            this.update(cx, |this, cx| {
                this.modals.show(match saved {
                    Ok(()) => crate::messages::message("Valise", format!("Valise \"{name}\" is saved to {host}")),
                    Err(err) => crate::messages::error(format!("Cannot save valise {name} to {host}\n{err}")),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Назва валізи вікна.
    pub(crate) fn valise_name(&self) -> Option<&str> {
        self.valise.as_ref().map(|valise| valise.name.as_str())
    }

    /// Заголовок вікна (P-13.1): валіза й хост табору; коли на екрані Shell
    /// layer — спереду який екран (SH-11.2).
    pub(crate) fn title_text(&self) -> String {
        let host = self.host_facts().name().unwrap_or_default();
        let shown = self.session.shell.shown();
        let shell = shown.map(|shown| format!("{} ", shown.title(self))).unwrap_or_default();
        // Поточний проєкт (PJ-1.5); на chat screen він уже в назві chat.
        let chat = matches!(shown, Some(crate::runs::ShellScreen::Run(id)) if self.session.shell.runs.get(id).is_some_and(|run| run.chat().is_some()));
        let project = self.current_project().filter(|_| !chat).map(|p| p.name.as_str());
        window_title(&shell, project, self.valise_name(), &host)
    }

    /// Сесію відкрито чи підхоплено: панелі — з того, що вікно несе в сесію,
    /// точки повернення валізи чи сесії, а валіза — в табір. Нова сесія
    /// стартує з порожнім списком файлів (bigjob screen-cache EK-6.4).
    pub(crate) fn session_started(&mut self, start: Start, cx: &mut Context<Self>) {
        self.startup_session(cx);
        match start {
            Start::Opened { dirs } => {
                let restore = self.valise.as_mut().and_then(|valise| valise.restore.take());
                if let Some(carried) = self.link.take_pending_dirs() {
                    for (side, dir) in [Side::Left, Side::Right].into_iter().zip(carried) {
                        self.load_nearest(side, dir, None, cx);
                    }
                } else if let Some(point) = restore {
                    self.restore_point(point, cx);
                } else {
                    // Інша валіза без точки повернення поточного не приносить (PJ-1.7).
                    self.project = None;
                    for (side, dir) in [Side::Left, Side::Right].into_iter().zip(dirs) {
                        self.navigate(side, crate::panelload::Nav::Load(dir), cx);
                    }
                }
            }
            // Підхоплена сесія (S-5.2): вікно з її точки повернення; список
            // файлів — у сесії, екран — лише там, де людина була (EK-5.6).
            Start::PickedUp { dirs, return_point } => {
                self.link.return_point_known(return_point.clone());
                if return_point.is_empty() {
                    for (side, dir) in [Side::Left, Side::Right].into_iter().zip(dirs) {
                        self.navigate(side, crate::panelload::Nav::Load(dir), cx);
                    }
                } else {
                    let screen = self.restore_point(mc_valise::ReturnPoint::parse(&return_point), cx);
                    self.show_return_screen(&screen, cx);
                }
            }
        }
        self.send_valise(cx);
    }

    /// Розпакування валізи в таборі сесії (P-10.4): прив'язка сесії — і
    /// для нової сесії, і на кожному новому з'єднанні своєї, з новим
    /// приймачем подій (EN-8.1).
    pub(crate) fn send_valise(&mut self, cx: &mut Context<Self>) {
        let (Some(session), Some(valise)) = (self.quiet(), self.valise.as_ref()) else {
            // Без валізи — shells одразу.
            self.valise_ready(cx);
            return;
        };
        let (store, id, name) = (valise.store.clone(), valise.id.clone(), valise.name.clone());
        let queue = valise.queue();
        let (this, acx) = (cx.entity().downgrade(), cx.to_async());
        let binder: mc_session::Binder = std::rc::Rc::new(move |session: &mc_session::Session| {
            let (store, id, name, queue, this, mut cx, session) = (store.clone(), id.clone(), name.clone(), queue.clone(), this.clone(), acx.clone(), session.clone());
            Box::pin(async move {
                // Історія — свіжа з валізи; табір зливає її зі своєю робочою
                // копією й повертає злиття — воно й іде у валізу
                // (doc/SPEC-zmc.md §30.17 V-5.2).
                let history = store.read(files::BASH_HISTORY).ok().flatten().unwrap_or_default();
                let shellrc = store.read(files::SHELLRC).ok().flatten();
                // Hotlist і меню — теж свіжі: поки Pult не було, їх могли
                // змінити інші сесії (P-5.8).
                // Лише вікну, що досі в цій сесії: біндер старої валізи після
                // переїзду файлів нової не чіпає (SPEC transitions TS-12.5).
                for file in [files::HOTLIST, files::MENU, mc_valise::agents::PROJECTS] {
                    if let Ok(Some(content)) = store.read(file) {
                        this.update(&mut cx, |this, cx| {
                            if this.link.is_session(&session) {
                                this.apply_valise_file(file, &content, cx);
                            }
                        })
                        .ok();
                    }
                }
                let (reply, mut events) = session.valise().unpack(&id, &history, shellrc.as_deref(), &name);
                let sent = reply.await;
                if let Ok(merged) = &sent
                    && *merged != history
                {
                    let _turn = queue.lock().await;
                    let fresh = store.read(files::BASH_HISTORY).ok().flatten().unwrap_or_default();
                    let merged = mc_valise::merge_history(&fresh, merged);
                    if let Err(err) = store.write(files::BASH_HISTORY, merged) {
                        this.update(&mut cx, |this, cx| this.notice(format!("valise bash_history: {err}"), cx)).ok();
                    }
                }
                this.update(&mut cx, |this, cx| {
                    if let Err(err) = sent {
                        this.notice(format!("valise: {err}"), cx);
                    }
                    if this.link.is_session(&session) {
                        this.valise_ready(cx);
                    }
                })
                .ok();
                use futures::StreamExt as _;
                while let Some(event) = events.next().await {
                    let alive = this.update(&mut cx, |this, cx| this.valise_event(event, cx));
                    if alive.is_err() {
                        break;
                    }
                }
            }) as futures::future::LocalBoxFuture<'static, ()>
        });
        let first = session.keep(binder);
        cx.spawn(async move |_, _| first.await).detach();
    }

    /// Валізу розпаковано: Runner і приймач команд — раз на сесію; у
    /// підхопленій сесії ще й дзеркала її живих об'єктів зі списків Opsbox
    /// (EN-8.3).
    fn valise_ready(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.quiet() else { return };
        if session.runner().is_some() {
            return;
        }
        self.register_command_sink(cx);
        self.start_runner(cx);
        if session.take_adopting() {
            // Runs, Shell'и й операції підхопленої сесії — зі списків Opsbox
            // подіями сесії (SL-14.1, PT-3.18).
            let adopted = session.adopt();
            // Підхоплена сесія приносить свої Shell'и (SL-14.1).
            self.startup_shell = None;
            cx.spawn(async move |_, _| adopted.await).detach();
        } else {
            // На старті один Shell (SL-1.1): current_screen, Prompt під Panels.
            self.open_shell_showing(false, false, cx);
        }
    }

    fn valise_event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Changed { file, content } => self.apply_valise_file(&file, &content, cx),
        }
    }

    /// Файл валізи, змінений іншою сесією цього табору (P-11.1): показ —
    /// новий, у валізу нічого не пишеться.
    fn apply_valise_file(&mut self, file: &str, content: &[u8], cx: &mut Context<Self>) {
        match file {
            files::HOTLIST => self.apply_hotlist(content),
            files::MENU => {
                if let Some(valise) = self.valise.as_mut() {
                    valise.menu = Some(String::from_utf8_lossy(content).into_owned());
                }
            }
            files::HISTORY => {
                let history = History::parse(&String::from_utf8_lossy(content));
                self.camp_history = history.get(History::MOVE_CAMP);
                self.field_histories = history;
            }
            mc_valise::agents::PROJECTS => {
                self.projects = mc_valise::agents::parse_projects(&String::from_utf8_lossy(content));
            }
            _ => {}
        }
        cx.notify();
    }

    fn apply_hotlist(&mut self, content: &[u8]) {
        let (nodes, errors) = mc_config::hotlist::parse(&String::from_utf8_lossy(content));
        self.hotlist = nodes;
        self.hotlist_readonly = errors;
    }

    /// Файл валізи змінено в цій сесії цілим (меню): у валізу (P-12.2) і
    /// решті сесій цієї валізи в таборі (P-11.1).
    pub(crate) fn save_valise_file(&mut self, file: &'static str, content: Vec<u8>, cx: &mut Context<Self>) {
        let Some((store, queue)) = self.valise.as_ref().map(|valise| (valise.store.clone(), valise.queue())) else {
            return;
        };
        if let Some(host) = self.quiet() {
            let sent = host.valise().changed(file, &content);
            cx.spawn(async move |_, _| sent.await).detach();
        }
        cx.spawn(async move |this, cx| {
            let _turn = queue.lock().await;
            if let Err(err) = store.write(file, content) {
                this.update(cx, |this, cx| this.notice(format!("valise {file}: {err}"), cx)).ok();
            }
        })
        .detach();
    }

    /// Зміна hotlist — поверх того, що зараз лежить у валізі (P-12.2): свіжий
    /// файл, ця одна операція, запис цілим; показ — свіжий результат.
    pub(crate) fn save_hotlist_op(&mut self, op: mc_config::hotlist::Op, cx: &mut Context<Self>) {
        let Some((store, queue)) = self.valise.as_ref().map(|valise| (valise.store.clone(), valise.queue())) else {
            return;
        };
        let host = self.quiet();
        cx.spawn(async move |this, cx| {
            let _turn = queue.lock().await;
            let fresh = match store.read(files::HOTLIST) {
                Ok(bytes) => bytes.unwrap_or_default(),
                Err(err) => {
                    this.update(cx, |this, cx| this.notice(format!("valise hotlist: {err}"), cx)).ok();
                    return;
                }
            };
            let (mut nodes, errors) = mc_config::hotlist::parse(&String::from_utf8_lossy(&fresh));
            if errors {
                this.update(cx, |this, cx| this.notice("valise hotlist has errors: not written".to_string(), cx)).ok();
                return;
            }
            mc_config::hotlist::apply(&mut nodes, &op);
            let text = mc_config::hotlist::to_text(&nodes).into_bytes();
            if let Err(err) = store.write(files::HOTLIST, text.clone()) {
                this.update(cx, |this, cx| this.notice(format!("valise hotlist: {err}"), cx)).ok();
                return;
            }
            if let Some(host) = host {
                host.valise().changed(files::HOTLIST, &text).await;
            }
            this.update(cx, |this, cx| {
                this.apply_hotlist(&text);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Новий запис історії поля — поверх того, що зараз у валізі (P-12.2).
    pub(crate) fn valise_history_push(&mut self, field: &'static str, value: String, cx: &mut Context<Self>) {
        let Some((store, queue)) = self.valise.as_ref().map(|valise| (valise.store.clone(), valise.queue())) else {
            return;
        };
        let host = self.quiet();
        cx.spawn(async move |this, cx| {
            let _turn = queue.lock().await;
            let fresh = match store.read(files::HISTORY) {
                Ok(bytes) => bytes.unwrap_or_default(),
                Err(err) => {
                    this.update(cx, |this, cx| this.notice(format!("valise history: {err}"), cx)).ok();
                    return;
                }
            };
            let mut history = History::parse(&String::from_utf8_lossy(&fresh));
            history.push(field, &value);
            let text = history.render().into_bytes();
            if let Err(err) = store.write(files::HISTORY, text.clone()) {
                this.update(cx, |this, cx| this.notice(format!("valise history: {err}"), cx)).ok();
                return;
            }
            if let Some(host) = host {
                host.valise().changed(files::HISTORY, &text).await;
            }
        })
        .detach();
    }

    /// Панель прийшла в новий каталог — запис в історію каталогів валізи.
    pub(crate) fn valise_dirs_changed(&mut self, cx: &mut Context<Self>) {
        for (index, (side, field)) in [(Side::Left, History::DIR_LEFT), (Side::Right, History::DIR_RIGHT)].into_iter().enumerate() {
            let last = self.list(side).history().last().map(VfsPath::display);
            let Some(valise) = self.valise.as_mut() else {
                return;
            };
            if last.is_none() || valise.saved_dirs[index] == last {
                continue;
            }
            valise.saved_dirs[index] = last.clone();
            self.valise_history_push(field, last.unwrap_or_default(), cx);
        }
    }

    /// Точка повернення цієї сесії (P-10.3).
    pub(crate) fn return_point(&self) -> ReturnPoint {
        let panel = |side: Side| {
            let list = self.list(side);
            mc_valise::PanelPoint {
                dir: list.cwd.display(),
                mode: mode_name(self.mode(side)).to_string(),
                format: format_name(list.format).to_string(),
                sort: sort_name(list.sort.field).to_string(),
                reverse: list.sort.reverse,
                current: list.selected().map(|entry| entry.name.to_string_lossy().into_owned()).unwrap_or_default(),
            }
        };
        // Де людина зараз (EK-6.2): Run screen, Main log, екран пункту
        // списку сесії; місцевий екран і панелі — панелі.
        let screen = match self.session.shell.shown() {
            Some(crate::runs::ShellScreen::Run(id)) => format!("run:{id}"),
            Some(crate::runs::ShellScreen::Shell(id)) => format!("shell:{id}"),
            Some(crate::runs::ShellScreen::Runs) => "log".to_string(),
            None => match self.screen_by_id(self.active_screen()) {
                Some(crate::screens::Screen::File(file)) => file.entry().map_or_else(|| "panels".to_string(), |entry| format!("file:{entry}")),
                _ => "panels".to_string(),
            },
        };
        let project = self.current_project().map(|p| p.name.clone()).unwrap_or_default();
        ReturnPoint { project, right_active: self.active == Side::Right, panels: [panel(Side::Left), panel(Side::Right)], screen }
    }

    /// Запакування, коли сесія закривається (P-12.2, P-12.4): історія bash
    /// табору злиттям у валізу (doc/SPEC-zmc.md §30.17 V-5.3) і точка
    /// повернення — останніми в черзі записів валізи: хто чекає їх, чекає й
    /// усього, що ще не записане.
    pub(crate) fn write_return_point(&self) -> Option<impl std::future::Future<Output = ()> + 'static + use<>> {
        let valise = self.valise.as_ref()?;
        let (store, queue) = (valise.store.clone(), valise.queue());
        let camp_history = self.quiet().map(|host| host.valise().pack_bash_history());
        // Валіза завжди пам'ятає, де людина зупинилась (PJ-1.6a).
        let text = self.return_point().render();
        Some(async move {
            let camp_history = match camp_history {
                Some(camp_history) => camp_history.await.unwrap_or_else(|err| {
                    log::warn!("bash history of the camp: {err}");
                    None
                }),
                None => None,
            };
            let _turn = queue.lock().await;
            if let Some(camp_history) = camp_history {
                let valise_history = store.read(files::BASH_HISTORY).ok().flatten().unwrap_or_default();
                let merged = mc_valise::merge_history(&valise_history, &camp_history);
                if merged != valise_history {
                    let _ = store.write(files::BASH_HISTORY, merged);
                }
            }
            if store.write(files::LEFTOFF, text.into_bytes()).is_ok() {
                let _ = store.remove(files::OLD_LEFTOFF);
            }
        })
    }

    /// Панелі й проєкт з точки повернення; повертає, де людина була
    /// (`screen=`, EK-6.2).
    pub(crate) fn restore_point(&mut self, point: ReturnPoint, cx: &mut Context<Self>) -> String {
        // Назва як є: проєкту, якого вже нема у валізі, `current_project` не
        // дасть (PJ-1.6).
        self.project = Some(point.project.clone()).filter(|name| !name.is_empty());
        for (side, panel) in [Side::Left, Side::Right].into_iter().zip(&point.panels) {
            self.set_mode(side, match panel.mode.as_str() {
                "info" => crate::navigation::PanelMode::Info,
                "quickview" => crate::navigation::PanelMode::QuickView,
                _ => crate::navigation::PanelMode::Listing,
            });
            let list = self.list_mut(side);
            if let Some(format) = [mc_panel::ListFormat::Full, mc_panel::ListFormat::Brief, mc_panel::ListFormat::Long, mc_panel::ListFormat::User]
                .into_iter()
                .find(|format| format_name(*format) == panel.format)
            {
                list.set_format(format);
            }
            if let Some(field) = mc_panel::SortField::ALL.into_iter().chain([mc_panel::SortField::Unsorted]).find(|field| sort_name(*field) == panel.sort) {
                list.sort.field = field;
            }
            list.sort.reverse = panel.reverse;
            let dir = VfsPath::parse(&panel.dir).unwrap_or_else(|| list.cwd.clone());
            let select = (!panel.current.is_empty()).then(|| std::ffi::OsString::from(&panel.current));
            self.load_nearest(side, dir, select, cx);
        }
        self.active = if point.right_active { Side::Right } else { Side::Left };
        point.screen
    }

    /// Екран, де людина була в підхопленій сесії (EK-5.6): екран лише
    /// цього пункту списку, Main log чи Run screen; решта пунктів лишається
    /// в Alt+`. Пункту чи Run, якого вже нема, відповідають панелі.
    fn show_return_screen(&mut self, screen: &str, cx: &mut Context<Self>) {
        match screen.split_once(':') {
            Some(("file", entry)) => {
                let (Ok(entry), Some(host)) = (entry.parse::<u64>(), self.quiet()) else {
                    return;
                };
                let list = host.list_entries();
                cx.spawn(async move |this, cx| {
                    let Some(found) = list.await.ok().and_then(|entries| entries.into_iter().find(|item| item.entry == entry)) else {
                        return;
                    };
                    use mc_session::document::EntryHow;
                    let how = match found.how {
                        EntryHow::Edit => crate::open::Open::Edit,
                        EntryHow::View => crate::open::Open::View,
                        EntryHow::Raw => crate::open::Open::Raw,
                    };
                    this.update(cx, |this, cx| {
                        this.with_window(move |this, window, cx| this.open_file(crate::open::OpenRequest::new(found.place, how).entry(entry), window, cx), cx);
                    })
                    .ok();
                })
                .detach();
            }
            // Run приходить подією підхоплення пізніше: показ — тоді.
            Some(("run", id)) => self.session.return_run = id.parse().ok(),
            None if screen == "log" => {
                self.show_shell_screen(crate::runs::ShellScreen::Runs);
                cx.notify();
            }
            _ => {}
        }
    }

    /// Панель — у `dir`, а якщо його на хості табору нема, — у найближчий
    /// наявний вище, з кореня — у домашній каталог (P-10.3).
    pub(crate) fn load_nearest(&mut self, side: Side, dir: VfsPath, select: Option<std::ffi::OsString>, cx: &mut Context<Self>) {
        let Some(host) = self.quiet() else {
            self.load_and_select(side, dir, select, cx);
            return;
        };
        let panel = self.content_target(side);
        cx.spawn(async move |this, cx| {
            let mut candidate = Some(dir.clone());
            let mut found = None;
            while let Some(path) = candidate {
                if host.files().metadata(&path, true).await.is_ok_and(|meta| meta.is_dir()) {
                    found = Some(path);
                    break;
                }
                candidate = path.parent();
            }
            this.update(cx, |this, cx| {
                // Людина вже повела панель далі — не перекидати її назад.
                if !this.still(&panel) {
                    return;
                }
                let exact = found.as_ref() == Some(&dir);
                let target = found
                    .or_else(|| this.host_facts().home().map(VfsPath::Local))
                    .unwrap_or_else(|| VfsPath::Local("/".into()));
                this.load_and_select(side, target, if exact { select } else { None }, cx);
            })
            .ok();
        })
        .detach();
    }
}

/// Заголовок вікна з частин (P-13.1, PJ-1.5): екран Shell layer, поточний
/// проєкт, валіза, хост. Без валізи проєкту нема.
fn window_title(shell: &str, project: Option<&str>, valise: Option<&str>, host: &str) -> String {
    match valise {
        Some(name) => {
            let project = project.map(|p| format!("{p} · ")).unwrap_or_default();
            format!("{shell}{project}{name} @{host} — ZMC")
        }
        None => format!("{shell}@{host} — ZMC"),
    }
}

#[cfg(test)]
mod tests {
    use super::window_title;

    #[test]
    fn заголовок_з_поточним_проєктом() {
        assert_eq!(window_title("", Some("zmc"), Some("work"), "box"), "zmc · work @box — ZMC");
        assert_eq!(window_title("", None, Some("work"), "box"), "work @box — ZMC");
        // На chat screen проєкт уже в назві chat — його не передають.
        assert_eq!(window_title("✳ fix [zmc] ", None, Some("work"), "box"), "✳ fix [zmc] work @box — ZMC");
        assert_eq!(window_title("", None, None, "box"), "@box — ZMC");
    }
}
