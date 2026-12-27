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
    /// Останні каталоги історій панелей, які вже у валізі.
    saved_dirs: [Option<mc_vfs::Stored>; 2],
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

    #[cfg(test)]
    pub(crate) fn for_test(name: &str) -> Self {
        Self { name: name.to_string(), id: String::new(), store: Store::local(std::path::PathBuf::from("/nonexistent")), machine: None, origin: None, menu: None, saved_dirs: Default::default(), writes: Default::default() }
    }
}

/// Валіза, прочитана до переходу (TS-10.1): стан, табір з її `valise.conf`
/// і те, що вікно застосує на вході.
pub(crate) struct OpenedValise {
    pub(crate) state: ValiseState,
    /// Точка повернення валізи: чекає першої сесії (`Binding`, WB-1.2).
    restore: Option<ReturnPoint>,
    conf_camp: String,
    hotlist: Vec<u8>,
    history: History,
    projects: Vec<u8>,
}

impl OpenedValise {
    fn new(name: String, machine: Option<String>, store: Store, origin: Option<Origin>, loaded: Loaded) -> Self {
        let history = History::parse(&String::from_utf8_lossy(loaded.history.as_deref().unwrap_or_default()));
        let saved_dirs = [0, 1].map(|side| history.dirs(side).last().cloned());
        let state = ValiseState {
            name,
            id: loaded.conf.id,
            store,
            machine,
            origin,
            menu: loaded.menu.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
            saved_dirs,
            writes: Default::default(),
        };
        let restore = loaded.ret.map(|bytes| ReturnPoint::parse(&String::from_utf8_lossy(&bytes)));
        Self { state, restore, conf_camp: loaded.conf.camp, hotlist: loaded.hotlist.unwrap_or_default(), history, projects: loaded.projects.unwrap_or_default() }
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
    /// локальний табір. Валіза читається до входу (TS-10.1); не відкрилась
    /// (не прочиталась, табір не розібрався, Esc) — локальний табір без
    /// валізи, як `zmc` без валізи за замовчуванням, і повідомлення про причину (WB-2.3,
    /// R-102): вікно не лишається без сесії.
    pub fn open_valise(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        let Some(name) = name else {
            self.enter_local(cx);
            return;
        };
        self.read_valise(name, |this, opened, cx| match opened.camp() {
            Ok(camp) => {
                let destination = crate::link::Destination { camp, valise: crate::link::NewValise::Replace(Some(Box::new(opened))), take: mc_session::Take::New, pending: Default::default() };
                this.enter_camp(destination, crate::link::Leave::Gone, cx);
            }
            Err(err) => {
                let name = opened.state.name.clone();
                this.enter_local(cx);
                this.valise_failed(&name, format!("Cannot open valise {name}\n{err}"), cx);
            }
        }, |this, cx| this.enter_local(cx), cx);
    }

    /// Локальний табір без валізи (P-13.1): валізи за замовчуванням нема чи вона
    /// не відкрилась.
    fn enter_local(&mut self, cx: &mut Context<Self>) {
        let destination = crate::link::Destination { camp: crate::camp::Camp::Pult, valise: crate::link::NewValise::Replace(None), take: mc_session::Take::New, pending: Default::default() };
        self.enter_camp(destination, crate::link::Leave::Gone, cx);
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
        let questions = self.ssh_questions(cx);
        let text = format!("Opening valise {name}");
        let reading = async move {
            // Поінтер — копією оригіналу в кеші (VL-6.1).
            let opened = match &place {
                Place::Local(dir) => Ok((Store::local(dir.clone()), None)),
                Place::Remote { machine, name } => match Origin::open(machine, name, false, &questions).await {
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
        // Поточний проєкт належить валізі (PJ-1.7): інша валіза приносить
        // свій лише точкою повернення (R-108, R-247).
        self.project = None;
        let Some(opened) = opened else {
            self.binding.replace(None);
            self.projects.clear();
            self.field_histories = Default::default();
            // Історії каталогів і хостів — теж валізи (P-12.5, P-15.3, R-484).
            for side in [Side::Left, Side::Right] {
                self.list_mut(side).set_history(Vec::new());
            }
            self.camp_history.clear();
            self.apply_hotlist(&[]);
            return;
        };
        let OpenedValise { state, restore, conf_camp: _, hotlist, history, projects } = opened;
        let mut list = mc_valise::ValiseList::load();
        list.opened(&state.name);
        self.save_valise_list(&list, cx);
        self.set_projects(mc_valise::agents::parse_projects(&String::from_utf8_lossy(&projects)), cx);
        self.apply_hotlist(&hotlist);
        for (index, side) in [Side::Left, Side::Right].into_iter().enumerate() {
            let dirs = history.dirs(index).iter().filter_map(|dir| VfsPath::parse_stored(dir.as_str())).collect();
            self.list_mut(side).set_history(dirs);
        }
        self.camp_history = history.get(History::MOVE_CAMP);
        self.field_histories = history;
        self.binding.replace(Some((state, restore)));
    }

    /// `ValiseSave` (VL-6.3): кеш валізи за поінтером — в оригінал; лише
    /// цією командою.
    pub(crate) fn valise_save(&mut self, _: &ValiseSave, _w: &mut gpui::Window, cx: &mut Context<Self>) {
        let reply = self.command_part();
        self.valise_save_checked(true, reply, cx);
    }

    /// `check` — звірити оригінал з відбитком (VF-2.1, R-16): змінений в
    /// іншому місці — питання людині, перш ніж затерти. Валіза — поточна
    /// (WB-3.2, R-460): з валізою, з якою сесія не стартувала, поточної
    /// валізи у вікна нема (P-13.2).
    fn valise_save_checked(&mut self, check: bool, reply: Option<crate::cmd_server::CommandReply>, cx: &mut Context<Self>) {
        // Кінець — і для `zmc-cmd` (CI-2.7, AO-3.8, R-115): без валізи —
        // відмова з показаним текстом; локальна — зберігати нічого, усе вже
        // збережено (VL-6.4).
        let Some(valise) = self.binding.current() else {
            const NONE: &str = "There is no valise in this window";
            self.modals.message("Valise", NONE);
            if let Some(reply) = reply {
                reply.fail(NONE);
            }
            cx.notify();
            return;
        };
        let Some(origin) = valise.origin.clone() else {
            self.modals.message("Valise", "The valise is local: it is saved as you go");
            if let Some(reply) = reply {
                reply.done();
            }
            cx.notify();
            return;
        };
        let (name, host, queue) = (valise.name.clone(), valise.machine.clone().unwrap_or_default(), valise.queue());
        let cache = valise.store.clone();
        // Точка повернення «де я зараз» — у кеш перед пакуванням: інакше в
        // оригінал за поінтером вона не доходить ніколи (PJ-1.6a, VL-6.3,
        // R-86). Лише поки вікно тримає сесію (WB-2.2).
        let point = self.return_point_valise().is_some().then(|| self.return_point().render());
        // Відповідь `zmc-cmd` (`reply`) — після збереження, з тим самим
        // текстом, що людині (CI-2.7, R-143).
        let questions = self.ssh_questions(cx);
        cx.spawn(async move |this, cx| {
            if let Err(err) = origin.reach(&questions).await {
                let text = format!("Cannot save valise {name} to {host}\n{err}");
                this.update(cx, |this, cx| {
                    // Відмову відповідати `ssh` людина бачила сама.
                    if err != mc_vfs::VfsError::Cancelled {
                        this.modals.show(crate::messages::error(text.clone()));
                    }
                    if let Some(reply) = reply {
                        reply.fail(text);
                    }
                    cx.notify();
                })
                .ok();
                return;
            }
            if check && origin.changed_elsewhere().await {
                this.update(cx, |this, cx| {
                    let text = format!("The valise \"{name}\" on {host} has changed\nsince it was opened here. Overwrite it?");
                    this.modals.show(crate::query::QueryDialog::new("Valise", text, &["&Yes", "&No"], 1, true, move |this, answer, _, cx| {
                        if answer == Some(0) {
                            this.valise_save_checked(false, reply, cx);
                        } else if let Some(reply) = reply {
                            reply.fail("The original valise has changed; not saved");
                        }
                    }).boxed());
                    cx.notify();
                })
                .ok();
                return;
            }
            // Після записів, що ще в черзі: у кеші — усе, що є.
            let _turn = queue.lock().await;
            if let Some(point) = point
                && cache.write(files::LEFTOFF, point.into_bytes()).is_ok()
            {
                let _ = cache.remove(files::OLD_LEFTOFF);
            }
            let saved = origin.save(&cache).await;
            this.update(cx, |this, cx| {
                match saved {
                    Ok(()) => {
                        this.modals.show(crate::messages::message("Valise", format!("Valise \"{name}\" is saved to {host}")));
                        if let Some(reply) = reply {
                            reply.done();
                        }
                    }
                    Err(err) => {
                        let text = format!("Cannot save valise {name} to {host}\n{err}");
                        this.modals.show(crate::messages::error(text.clone()));
                        if let Some(reply) = reply {
                            reply.fail(text);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Назва валізи вікна.
    pub(crate) fn valise_name(&self) -> Option<&str> {
        self.binding.valise().map(|valise| valise.name.as_str())
    }

    /// Заголовок вікна (P-13.1): валіза й хост табору; коли на екрані Shell
    /// layer — спереду який екран (SH-11.2).
    pub(crate) fn title_text(&self) -> String {
        // Без сесії фактів хоста нема — у заголовку адреса табору (R-497).
        let host = match (self.host_facts().name(), &self.camp) {
            (Some(name), _) => name,
            (None, crate::camp::Camp::Pult) => String::new(),
            (None, camp) => camp.label(),
        };
        let shown = self.session.shell.shown();
        let shell = shown.map(|shown| format!("{} ", shown.title(self))).unwrap_or_default();
        // Поточний проєкт (PJ-1.5); на chat screen свого проєкту він уже в
        // назві chat. Chat іншого проєкту (прибраного з валізи, чи поточним
        // став інший з Projects) його не заступає (R-39).
        let chat_project = match shown {
            Some(crate::runs::ShellScreen::Run(id)) => self.session.shell.runs.get(id).and_then(|run| run.chat()).map(|chat| chat.project.as_str()),
            _ => None,
        };
        let project = self.current_project().map(|p| p.name.as_str()).filter(|name| chat_project != Some(*name));
        // Без сесії поточної валізи нема (P-13.2): у заголовку — лише табір
        // (R-497).
        window_title(&shell, project, self.held_valise_name(), &host)
    }

    /// Сесію відкрито чи підхоплено: панелі — з того, що вікно несе в сесію,
    /// точки повернення валізи чи сесії, а валіза — в табір. Нова сесія
    /// стартує з порожнім списком файлів (bigjob screen-cache EK-6.4).
    pub(crate) fn session_started(&mut self, start: Start, cx: &mut Context<Self>) {
        self.startup_session(cx);
        // Валіза вікна стає поточною; точка повернення, що чекала, — лише
        // новій сесії (WB-1.2).
        let restore = self.binding.start();
        match start {
            Start::Opened { dirs } => {
                if let Some(carried) = self.link.take_pending_dirs() {
                    let home = VfsPath::Local(self.host_facts().home().unwrap_or_else(|| "/".into()));
                    for (side, dir) in [Side::Left, Side::Right].into_iter().zip(carried) {
                        self.load_nearest(side, dir.unwrap_or_else(|| home.clone()), None, cx);
                    }
                } else if let Some(point) = restore {
                    self.restore_point(point, cx);
                } else {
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
        let (Some(session), Some(valise)) = (self.quiet(), self.binding.valise()) else {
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
                // переїзду файлів нової не чіпає (SPEC transitions TS-12.4).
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
                // Помилки — теж лише вікну, що досі в цій сесії (WB-5.2, R-517):
                // вікно, що вже пішло, чужої валізи не знає.
                if let Ok(merged) = &sent
                    && *merged != history
                {
                    let _turn = queue.lock().await;
                    if let Err(err) = merge_bash_history(&store, merged) {
                        this.update(&mut cx, |this, cx| {
                            if this.link.is_session(&session) {
                                this.notice(format!("valise bash_history: {err}"), cx);
                            }
                        })
                        .ok();
                    }
                }
                this.update(&mut cx, |this, cx| {
                    if !this.link.is_session(&session) {
                        return;
                    }
                    if let Err(err) = sent {
                        this.notice(format!("valise: {err}"), cx);
                    }
                    this.valise_ready(cx);
                })
                .ok();
                use futures::StreamExt as _;
                while let Some(event) = events.next().await {
                    // Вікно вже не в цій сесії — події її валізи не його (TS-12.4, R-630).
                    let alive = this.update(&mut cx, |this, cx| {
                        if this.link.is_session(&session) {
                            this.valise_event(event, cx);
                        }
                    });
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
            cx.spawn(async move |this, cx| {
                let no_shells = adopted.await;
                this.update(cx, |this, cx| {
                    if !this.link.is_session(&session) {
                        return;
                    }
                    if no_shells {
                        // Піднята з диска Shell'ів не має: перший — як на
                        // старті (SL-14.1).
                        this.open_shell_showing(false, false, cx);
                    } else {
                        this.startup_shell = None;
                    }
                })
                .ok();
            })
            .detach();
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
                if let Some(valise) = self.binding.valise_mut() {
                    valise.menu = Some(String::from_utf8_lossy(content).into_owned());
                }
            }
            files::HISTORY => {
                let history = History::parse(&String::from_utf8_lossy(content));
                self.camp_history = history.get(History::MOVE_CAMP);
                self.field_histories = history;
            }
            mc_valise::agents::PROJECTS => {
                let fresh = mc_valise::agents::parse_projects(&String::from_utf8_lossy(content));
                // Перейменування в іншому вікні валізи: проєкт, якого не
                // стало, і новий з тим самим непорожнім каталогом — одна річ
                // під новою назвою (PJ-1.4, R-194).
                let renamed: Vec<(String, String)> = self
                    .projects
                    .iter()
                    .filter(|gone| !gone.dir.is_empty() && !fresh.iter().any(|p| p.name == gone.name))
                    .filter_map(|gone| {
                        let mut same = fresh.iter().filter(|p| p.dir == gone.dir && !self.projects.iter().any(|known| known.name == p.name));
                        match (same.next(), same.next()) {
                            (Some(new), None) => Some((gone.name.clone(), new.name.clone())),
                            _ => None,
                        }
                    })
                    .collect();
                self.set_projects(fresh, cx);
                for (old, new) in renamed {
                    self.project_renamed(&old, &new);
                }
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

    /// Файл валізи змінено в цій сесії цілим (меню): у валізу по черзі
    /// валізи (P-12.2) і решті сесій цієї валізи в таборі (P-11.1). Майбутнє
    /// — результат запису: він частина запису екрана (QD-1.5). `None` —
    /// валізи нема.
    pub(crate) fn valise_file_write(&mut self, file: &'static str, content: Vec<u8>, cx: &mut Context<Self>) -> Option<impl std::future::Future<Output = Result<(), String>> + 'static + use<>> {
        let (store, queue) = self.binding.valise().map(|valise| (valise.store.clone(), valise.queue()))?;
        if let Some(host) = self.quiet() {
            let sent = host.valise().changed(file, &content);
            cx.spawn(async move |_, _| sent.await).detach();
        }
        Some(async move {
            let _turn = queue.lock().await;
            store.write(file, content).map_err(|err| format!("valise {file}: {err}"))
        })
    }

    /// Зміна hotlist — поверх того, що зараз лежить у валізі (P-12.2): свіжий
    /// файл, ця одна операція, запис цілим; показ — свіжий результат.
    pub(crate) fn save_hotlist_op(&mut self, op: mc_config::hotlist::Op, cx: &mut Context<Self>) {
        let Some((store, queue)) = self.binding.valise().map(|valise| (valise.store.clone(), valise.queue())) else {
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

    /// Новий запис історії поля чи каталогу — поверх того, що зараз у валізі (P-12.2).
    pub(crate) fn valise_history_push(&mut self, record: HistoryRecord, cx: &mut Context<Self>) {
        let Some((store, queue)) = self.binding.valise().map(|valise| (valise.store.clone(), valise.queue())) else {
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
            match &record {
                HistoryRecord::Field(field, value) => history.push(field, value),
                HistoryRecord::Dir(side, dir) => history.push_dir(*side, dir),
            }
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
        for (index, side) in [Side::Left, Side::Right].into_iter().enumerate() {
            // Оборотною формою (PF-1.2, R-357): каталог з ім'ям не в UTF-8
            // вертається тим самим.
            let Some(last) = self.list(side).history().last().map(VfsPath::stored) else {
                continue;
            };
            let Some(valise) = self.binding.valise_mut() else {
                return;
            };
            if valise.saved_dirs[index].as_ref() == Some(&last) {
                continue;
            }
            valise.saved_dirs[index] = Some(last.clone());
            self.valise_history_push(HistoryRecord::Dir(index, last), cx);
        }
    }

    /// Панель у точці повернення (P-10.3): одна для точки повернення сесії й
    /// для нової валізи (PF-1.2, R-373). Каталог і ім'я — оборотною формою: ім'я
    /// не в UTF-8 вертається тим самим (stored-path SP-1.3, R-381).
    pub(crate) fn panel_point(&self, side: Side) -> mc_valise::PanelPoint {
        let list = self.list(side);
        mc_valise::PanelPoint {
            dir: list.cwd.stored(),
            mode: mode_name(self.mode(side)).to_string(),
            format: format_name(list.format).to_string(),
            sort: sort_name(list.sort.field).to_string(),
            reverse: list.sort.reverse,
            case_sensitive: Some(list.sort.case_sensitive),
            exec_first: Some(list.sort.exec_first),
            current: list.selected().map(|entry| mc_vfs::name::encode(std::os::unix::ffi::OsStrExt::as_bytes(entry.name.as_os_str()))).unwrap_or_default(),
        }
    }

    /// Точка повернення цієї сесії (P-10.3).
    pub(crate) fn return_point(&self) -> ReturnPoint {
        let panel = |side: Side| self.panel_point(side);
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

    /// Валіза, з якою у вікні стартувала сесія (P-13.2, R-168); вікно без
    /// сесії поточної валізи не має.
    pub(crate) fn held_valise_name(&self) -> Option<&str> {
        self.binding.current().map(|valise| valise.name.as_str())
    }

    /// Запакування, коли сесія закривається (P-12.2, P-12.4): історія bash
    /// табору злиттям у валізу (doc/SPEC-zmc.md §30.17 V-5.3) і точка
    /// повернення — останніми в черзі записів валізи: хто чекає їх, чекає й
    /// усього, що ще не записане. Лише з тримання сесії (WB-2.2): без неї
    /// вихід і переїзд точки повернення не пишуть (EK-4.6, R-206).
    pub(crate) fn write_return_point(&self) -> Option<impl std::future::Future<Output = ()> + 'static + use<>> {
        let valise = self.return_point_valise()?;
        let (store, queue) = (valise.store.clone(), valise.queue());
        let camp_history = self.quiet().map(|host| host.valise().pack_bash_history());
        // Валіза завжди пам'ятає, де людина зупинилась (PJ-1.6a).
        let text = self.return_point().render();
        Some(async move {
            // Точка повернення — першою під чергою: вона вже готова, і
            // підвисла відповідь табору з історією bash не має її забрати
            // з собою, коли вихід обриває очікування (R-68).
            {
                let _turn = queue.lock().await;
                if store.write(files::LEFTOFF, text.into_bytes()).is_ok() {
                    let _ = store.remove(files::OLD_LEFTOFF);
                }
            }
            let camp_history = match camp_history {
                Some(camp_history) => camp_history.await.unwrap_or_else(|err| {
                    log::warn!("bash history of the camp: {err}");
                    None
                }),
                None => None,
            };
            if let Some(camp_history) = camp_history {
                let _turn = queue.lock().await;
                if let Err(err) = merge_bash_history(&store, &camp_history) {
                    log::warn!("valise bash_history: {err}");
                }
            }
        })
    }

    /// Панелі й проєкт з точки повернення; повертає, де людина була
    /// (`screen=`, EK-6.2).
    pub(crate) fn restore_point(&mut self, point: ReturnPoint, cx: &mut Context<Self>) -> String {
        // Назва як є: проєкту, якого вже нема у валізі, `current_project` не
        // дасть (PJ-1.6).
        self.project = Some(point.project.clone()).filter(|name| !name.is_empty());
        for side in [Side::Left, Side::Right] {
            // Списком спершу обидві: режим іде тим самим правилом, що з меню
            // (хоч одна панель — список, R-74).
            self.set_mode(side, crate::navigation::PanelMode::Listing);
        }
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
            let typical = mc_panel::SortSpec::default();
            list.sort.case_sensitive = panel.case_sensitive.unwrap_or(typical.case_sensitive);
            list.sort.exec_first = panel.exec_first.unwrap_or(typical.exec_first);
            let dir = VfsPath::parse_stored(panel.dir.as_str()).unwrap_or_else(|| list.cwd.clone());
            let select = (!panel.current.is_empty()).then(|| mc_vfs::name::to_path(&panel.current).into_os_string());
            self.load_nearest(side, dir, select, cx);
        }
        self.active = if point.right_active { Side::Right } else { Side::Left };
        // Активна — панель зі списком, як після меню (R-74).
        if self.mode(self.active) != crate::navigation::PanelMode::Listing {
            self.active = self.active.other();
        }
        point.screen
    }

    /// Екран, де людина була в підхопленій сесії (EK-5.6): екран лише
    /// цього пункту списку, Main log, Run screen чи Shell; решта пунктів лишається
    /// в Alt-`. Пункту чи Run, якого вже нема, відповідають панелі.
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
            // Shell теж приходить подією підхоплення (SL-14.1, R-159).
            Some(("shell", id)) => self.session.return_shell = id.parse().ok(),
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
        let panel = self.nav_target(side);
        cx.spawn(async move |this, cx| {
            // Вгору — лише коли каталогу нема (P-10.3). Сервер, що питає
            // пароль чи недосяжний (`Connect`), — той самий шлях звичайним
            // завантаженням: воно дасть питання чи діалог з'єднання (P-5.4),
            // а не мовчазну домівку (R-87).
            let mut candidate = Some(dir.clone());
            let mut found = None;
            let mut connect = false;
            while let Some(path) = candidate {
                match host.files().metadata(&path, true).await {
                    Ok(meta) if meta.is_dir() => {
                        found = Some(path);
                        break;
                    }
                    Err(mc_vfs::VfsError::Connect(_) | mc_vfs::VfsError::ConnectAsks) => {
                        connect = true;
                        break;
                    }
                    _ => {}
                }
                candidate = path.parent();
            }
            this.update(cx, |this, cx| {
                // Людина вже повела панель далі — не перекидати її назад.
                if !this.still(&panel) {
                    return;
                }
                if connect {
                    this.load_and_select(side, dir, select, cx);
                    return;
                }
                let exact = found.as_ref() == Some(&dir);
                // Підйом дійшов до кореня хоста табору — не корінь, а домівка
                // (P-10.3, R-107): `/` є завжди, і без цього гілка домівки
                // була б недосяжна.
                let found = found.filter(|path| exact || !matches!(path, VfsPath::Local(local) if local.parent().is_none()));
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

/// Історія bash табору — злиттям у `bash_history` валізи (V-5.3); одне
/// правило для розпакування й закриття. Не прочиталась — не «порожня»:
/// злиття поверх неї стерло б історію валізи (archReview261124 Н6, R-17);
/// тоді не пишеться нічого.
fn merge_bash_history(store: &Store, incoming: &[u8]) -> Result<(), String> {
    let fresh = store.read(files::BASH_HISTORY)?.unwrap_or_default();
    let merged = mc_valise::merge_history(&fresh, incoming);
    if merged == fresh {
        return Ok(());
    }
    store.write(files::BASH_HISTORY, merged)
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

/// Запис в історію валізи: поле введення — текстом, каталог панелі — оборотною
/// формою шляху (PF-1.2).
pub(crate) enum HistoryRecord {
    Field(&'static str, String),
    /// Панель (0 — ліва, 1 — права) і її каталог.
    Dir(usize, mc_vfs::Stored),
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
