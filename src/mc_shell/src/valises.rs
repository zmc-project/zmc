//! Діалог валіз (doc/SPEC-zmc.md §30 P-13.2), Move camp (P-13.5),
//! переїзд вікна в інший табір (P-13.3) і закриття сесії (P-13.4).

use mc_valise::NewValise;
use mc_widget::Input;

use super::*;
use crate::dialog::DialogKey;
use crate::dialog_base::{Widget, WidgetId};

/// Рядків списку.
const LIST_ROWS: usize = 12;
/// Ширина діалогу разом із рамкою й відступами.
pub(crate) const COLS: usize = 60;

/// Кнопки діалогу: Alt+літера, бо літери йдуть у поле Filter/New.
const BUTTONS: [&str; 4] = ["Set &default", "&Rename", "Re&move", "&Sessions"];
/// Віджети: список, поле Filter/New, кнопки `BUTTONS` з `V_BUTTON`.
const V_LIST: WidgetId = 0;
const V_FILTER: WidgetId = 1;
const V_BUTTON: WidgetId = 2;

pub(crate) struct ValiseRow {
    name: String,
    /// Ціль поінтера.
    pointer: Option<String>,
    /// Заданий default camp (лише в локальних валіз — поінтер без мережі не
    /// прочитати).
    camp: String,
    id: Option<String>,
    dead: bool,
}

pub(crate) struct ValisesDialog {
    rows: Vec<ValiseRow>,
    filter: Input,
    selected: usize,
    top: usize,
    default: Option<String>,
    /// Валізи з сесіями в локальному таборі (приходять із запиту).
    live: Vec<String>,
    /// Валізи з покинутими сесіями в локальному таборі (S-4.3).
    abandoned: Vec<String>,
    /// Фільтр, за яким стоїть вибір: змінився — вибір на перший рядок.
    filter_seen: String,
    end: ValisesEnd,
}

/// Чим скінчився діалог валіз.
#[derive(Clone, Copy)]
enum ValisesEnd {
    /// Enter — switch valise; Shift+Enter — нове вікно.
    Choose(bool),
    Rename,
    Remove,
}

impl ValisesDialog {
    /// Рядки, що проходять фільтр: підрядок без урахування регістру.
    fn visible(&self) -> Vec<&ValiseRow> {
        let filter = self.filter.value().to_lowercase();
        self.rows.iter().filter(|row| row.name.to_lowercase().contains(&filter)).collect()
    }

    /// Що створити, коли збігів нема.
    fn create(&self) -> Option<String> {
        let text = self.filter.value().trim();
        (!text.is_empty() && self.visible().is_empty()).then(|| text.to_string())
    }

    fn len(&self) -> usize {
        self.visible().len().max(usize::from(self.create().is_some()))
    }

    fn clamp(&mut self) {
        let len = self.len();
        self.selected = self.selected.min(len.saturating_sub(1));
        if self.selected < self.top {
            self.top = self.selected;
        }
        if self.selected >= self.top + LIST_ROWS {
            self.top = self.selected + 1 - LIST_ROWS;
        }
    }

    fn current(&self) -> Option<&ValiseRow> {
        self.visible().get(self.selected).copied()
    }

    /// Фільтр змінився (набір у поле) — вибір на перший рядок.
    fn sync(&mut self) {
        if self.filter.value() != self.filter_seen {
            self.filter_seen = self.filter.value().to_string();
            self.selected = 0;
            self.top = 0;
        }
        self.clamp();
    }

}

/// Куди переїжджає вікно (P-13.3): з готовим місцем призначення
/// (TS-10.1).
pub(crate) enum Relocation {
    /// Switch valise: інша валіза в її default camp.
    Switch { name: String, destination: crate::link::Destination },
    /// Move camp: та сама валіза в таборі хоста.
    Move { host: String, destination: crate::link::Destination },
    /// Підхоплення сесії табору вікна (bigjob session-pickup S-5.4);
    /// `label` — для заголовка.
    Pickup { label: String, destination: crate::link::Destination },
}

impl Relocation {
    fn destination(self) -> crate::link::Destination {
        match self {
            Relocation::Switch { destination, .. } | Relocation::Move { destination, .. } | Relocation::Pickup { destination, .. } => destination,
        }
    }
}

/// Нове вікно з валізою `name`: окремий процес Pult, від'єднаний (P-4.1).
/// Бінарник — цей самий, `/proc/self/exe`: після оновлення пакета файл за
/// шляхом уже іншої збірки чи `… (deleted)`, а вікно старої збірки має
/// відкрити вікно своєї — нова не пройде рукостискання зі старим Opsbox
/// (P-5.5).
fn spawn_window(name: &str) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt as _;
    let mut command = std::process::Command::new("/proc/self/exe");
    if let Some(arg0) = std::env::args_os().next() {
        command.arg0(arg0);
    }
    command.arg("-u").arg(name).stdin(std::process::Stdio::null());
    mc_paths::process::spawn_detached(&mut command)
}

impl McShell {
    /// `ValiseList` (Alt+Shift+V): поточна валіза першою, курсор — на
    /// попередній.
    pub(crate) fn valise_list(&mut self, _: &ValiseList, _w: &mut Window, cx: &mut Context<Self>) {
        let list = mc_valise::ValiseList::load();
        let dir = mc_valise::valises_dir().fs_path().to_path_buf();
        let entries = mc_valise::list_in(&dir);
        let mut names: Vec<String> = entries.iter().map(|entry| entry.name.clone()).collect();
        list.order(&mut names);
        if let Some(current) = self.valise_name().map(str::to_string)
            && let Some(at) = names.iter().position(|name| *name == current)
        {
            let name = names.remove(at);
            names.insert(0, name);
        }
        let rows: Vec<ValiseRow> = names
            .into_iter()
            .filter_map(|name| entries.iter().find(|entry| entry.name == name).cloned())
            .map(|entry| {
                let conf = mc_valise::read_conf(&dir, &entry);
                let dead = list.is_dead(&entry.name) || entry.pointer.as_deref().is_some_and(|t| mc_valise::remote_target(t).is_none());
                ValiseRow {
                    camp: conf.as_ref().map(|c| c.camp.clone()).unwrap_or_default(),
                    id: conf.map(|c| c.id),
                    pointer: entry.pointer,
                    name: entry.name,
                    dead,
                }
            })
            .collect();
        let selected = usize::from(rows.len() > 1 && self.valise.is_some());
        // Valises — діалог вікна: переживає зміну сесії (TS-2.2).
        let dialog = self.show_window_dialog(ValisesDialog {
            rows,
            filter: Input::new("", COLS - 18),
            selected,
            top: 0,
            default: list.default_valise().map(str::to_string),
            live: Vec::new(),
            abandoned: Vec::new(),
            filter_seen: String::new(),
            end: ValisesEnd::Choose(false),
        });
        cx.notify();
        // ● — з локального табору, без мережі (P-13.2).
        cx.spawn(async move |this, cx| {
            // Сесії табору (S-4.3); старий Opsbox — лише розпаковані валізи.
            let (live, abandoned) = match crate::pickup::local_camp_sessions().await {
                Some(rows) => (
                    rows.iter().map(|row| row.valise.clone()).collect(),
                    rows.iter().filter(|row| !row.held).map(|row| row.valise.clone()).collect(),
                ),
                None => (mc_session::valise::local_unpacked().await, Vec::new()),
            };
            this.update(cx, |this, cx| {
                this.modals.with::<ValisesDialog, _>(dialog, |dialog| {
                    dialog.live = live;
                    dialog.abandoned = abandoned;
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Enter — switch valise у цьому вікні, Shift+Enter — нове вікно; рядок
    /// `Create` — спершу нова валіза чи поінтер (P-13.2).
    fn valises_choose(&mut self, mut dialog: ValisesDialog, new_window: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Enter у полі закінчує діалог повз `action`: вибір — за фільтром,
        // який бачить людина (codeReview261017 R-05).
        dialog.sync();
        if let Some(text) = dialog.create() {
            self.valise_create(&text, new_window, window, cx);
            return;
        }
        let Some(name) = dialog.current().map(|row| row.name.clone()) else {
            return;
        };
        // Запис, що не є валізою (P-10.5), не відкривається — і сесія
        // заради нього не закривається.
        if let Err(err) = mc_valise::locate(&name) {
            self.modals.error(err);
            cx.notify();
            return;
        }
        if new_window {
            self.open_valise_window(&name, cx);
        } else if self.valise_name() != Some(name.as_str()) {
            self.switch_valise(name, cx);
        }
        let _ = window;
        cx.notify();
    }

    /// Switch valise (TS-10.1): спершу валіза — «Opening valise…» іде перед
    /// питаннями закриття; не відкрилась — вікно лишається у своїй сесії.
    /// Табір — default camp валізи.
    pub(crate) fn switch_valise(&mut self, name: String, cx: &mut Context<Self>) {
        self.read_valise(name.clone(), move |this, opened, cx| match opened.camp() {
            Ok(camp) => {
                let destination = crate::link::Destination { camp, valise: crate::link::NewValise::Replace(Some(Box::new(opened))), take: mc_session::Take::New, pending: Default::default() };
                this.with_window(move |this, window, cx| this.relocate_start(Relocation::Switch { name, destination }, window, cx), cx);
            }
            Err(err) => this.valise_failed(&name, format!("Cannot open valise {name}\n{err}"), cx),
        }, |_, _| {}, cx);
    }

    /// Нова валіза з рядка Filter/New: `valise`, `host:valise` — тут;
    /// `ptr->host:valise` — поінтер, а на `host` валіза створюється, якщо її
    /// там нема.
    fn valise_create(&mut self, text: &str, new_window: bool, window: &mut Window, cx: &mut Context<Self>) {
        let new = match NewValise::parse(text) {
            Ok(new) => new,
            Err(err) => {
                self.modals.error(err);
                cx.notify();
                return;
            }
        };
        let dir = mc_valise::valises_dir().fs_path().to_path_buf();
        let created = match &new {
            NewValise::Local { name, camp } => {
                // Локальна валіза з локальної сесії — у каталогах її панелей.
                let mut seed = Vec::new();
                if self.camp.same_as(camp) {
                    let mut point = mc_valise::ReturnPoint { right_active: self.active == Side::Right, ..Default::default() };
                    for (panel, side) in point.panels.iter_mut().zip([Side::Left, Side::Right]) {
                        panel.dir = self.list(side).cwd.display();
                    }
                    seed.push((mc_valise::files::LEFTOFF, point.render().into_bytes()));
                }
                mc_valise::create_in(&dir, name, camp, &seed).map(|_| ()).map_err(|err| format!("Cannot create valise {name}\n{err}"))
            }
            NewValise::Pointer { ptr, machine, name } => {
                mc_valise::create_pointer_in(&dir, ptr, machine, name).map_err(|err| format!("Cannot create pointer {ptr}\n{err}"))
            }
        };
        if let Err(err) = created {
            self.modals.error(err);
            cx.notify();
            return;
        }
        let entry = new.entry().to_string();
        match new {
            // Валізи на тій машині ще нема — створити, а потім відкривати.
            NewValise::Pointer { machine, name, .. } => {
                let asker = self.asker_client(cx);
                // Переїзд — із сесії, з якої його просили: якщо вікно вже в
                // іншій, валіза лише створена, і людині про це сказано.
                let link = self.link_target();
                cx.spawn_in(window, async move |this, cx| {
                    let made = crate::valise_origin::Origin::open(&machine, &name, true, asker).await;
                    this.update_in(cx, |this, window, cx| match made {
                        Ok(_) if new_window || this.still(&link) => this.open_created(entry, new_window, window, cx),
                        Ok(_) => {
                            this.modals.message("Valises", format!("Valise {name} is created on {machine}"));
                            cx.notify();
                        }
                        Err(err) => {
                            this.modals.error(format!("Cannot create valise {name} on {machine}\n{err}"));
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
            }
            NewValise::Local { .. } => self.open_created(entry, new_window, window, cx),
        }
    }

    fn open_created(&mut self, name: String, new_window: bool, _window: &mut Window, cx: &mut Context<Self>) {
        if new_window {
            self.open_valise_window(&name, cx);
        } else {
            self.switch_valise(name, cx);
        }
    }

    fn open_valise_window(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Err(err) = spawn_window(name) {
            self.modals.error(format!("Cannot open valise {name}\n{err}"));
            cx.notify();
        }
    }

    /// `Set default`: галочка на валізі `new`, `None` — зняти (P-10.6).
    fn valise_set_default(&mut self, new: Option<String>, cx: &mut Context<Self>) {
        let mut list = mc_valise::ValiseList::load();
        list.set_default(new.as_deref());
        self.save_valise_list(&list, cx);
        cx.notify();
    }

    /// `&Sessions`: сесії вибраної валізи в локальному таборі (S-4.3).
    fn valise_sessions(&mut self, valises: crate::modals::Ticket, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let valises = Some(valises);
        let handle = window.window_handle();
        // Своя сесія вікна в локальному таборі — позначена як поточна.
        let own = self.camp.own_local_session(self.link.id());
        cx.spawn(async move |this, cx| {
            let rows = crate::pickup::local_camp_sessions().await.unwrap_or_default();
            let rows: Vec<_> = rows
                .into_iter()
                .filter(|row| row.valise == id)
                .map(|mut row| {
                    row.current = Some(row.id) == own;
                    row
                })
                .collect();
            cx.update_window(handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    // Список сесій заміняє діалог валіз, як і раніше; знято
                    // його — то й відповіді нема кому.
                    let Some(valises) = valises.filter(|ticket| this.still(&crate::targets::Target::Modal(*ticket))) else {
                        return;
                    };
                    this.dismiss(valises, cx);
                    if rows.is_empty() {
                        this.modals.message("Sessions", "No sessions of this valise on this computer");
                        cx.notify();
                    } else {
                        this.show_sessions(rows, false, true, window, cx);
                    }
                })
                .ok();
            })
            .ok();
        })
        .detach();
    }

    /// Чи можна перейменувати чи видалити валізу: не поточну й не ту, що
    /// розпакована в локальному таборі.
    fn valise_busy(&self, row: &ValiseRow, live: &[String]) -> Option<String> {
        if self.valise_name() == Some(row.name.as_str()) {
            return Some(format!("Valise \"{}\" is open in this window", row.name));
        }
        row.id
            .as_ref()
            .filter(|id| live.contains(id))
            .map(|_| format!("Valise \"{}\" has sessions on this computer", row.name))
    }

    fn valise_rename_start(&mut self, dialog: ValisesDialog, cx: &mut Context<Self>) {
        let Some(row) = dialog.current() else {
            return;
        };
        if let Some(reason) = self.valise_busy(row, &dialog.live) {
            self.modals.message("Rename", reason);
            cx.notify();
            return;
        }
        let name = row.name.clone();
        self.modals.show(crate::input_dialog::InputDialog::new("Rename", format!("New name for \"{name}\":"), Input::new(name.clone(), 40), {
            let old = name;
            move |this, value, window, cx| {
                this.valise_rename(old, value, window, cx);
            }
        }).boxed());
        cx.notify();
    }

    pub(crate) fn valise_rename(&mut self, old: String, new: String, window: &mut Window, cx: &mut Context<Self>) {
        let new = new.trim().to_string();
        if new == old || new.is_empty() {
            self.valise_list(&ValiseList, window, cx);
            return;
        }
        if let Err(error) = mc_valise::rename(mc_valise::valises_dir().fs_path(), &old, &new) {
            self.modals.error(error);
            cx.notify();
            return;
        }
        let mut list = mc_valise::ValiseList::load();
        list.rename(&old, &new);
        self.save_valise_list(&list, cx);
        self.valise_list(&ValiseList, window, cx);
    }

    fn valise_remove_start(&mut self, dialog: ValisesDialog, cx: &mut Context<Self>) {
        let Some(row) = dialog.current() else {
            return;
        };
        if let Some(reason) = self.valise_busy(row, &dialog.live) {
            self.modals.message("Remove", reason);
            cx.notify();
            return;
        }
        let (name, pointer) = (row.name.clone(), row.pointer.is_some());
        let text = if pointer {
            format!("Remove valise pointer \"{name}\"?")
        } else {
            format!("Remove valise \"{name}\"?")
        };
        self.modals.show(crate::query::QueryDialog::new("Remove", text, &["&Yes", "&No"], 1, true, move |this, answer, window, cx| {
            this.valise_remove(answer == Some(0), name, window, cx);
        }).boxed());
        cx.notify();
    }

    /// Видалення: поінтер — лише симлінк, як `rm`; валіза — каталог цілком.
    pub(crate) fn valise_remove(&mut self, yes: bool, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if yes {
            if let Err(error) = mc_valise::remove(mc_valise::valises_dir().fs_path(), &name) {
                self.modals.error(error);
                cx.notify();
                return;
            }
            let mut list = mc_valise::ValiseList::load();
            list.remove(&name);
            self.save_valise_list(&list, cx);
        }
        self.valise_list(&ValiseList, window, cx);
    }

    /// `MoveCamp` (Alt+Shift+M): рядок хоста з попереднім значенням
    /// історії (P-13.5).
    pub(crate) fn move_camp(&mut self, _: &MoveCamp, _w: &mut Window, cx: &mut Context<Self>) {
        let last = self.camp_history.last().cloned().unwrap_or_default();
        self.modals.show(crate::input_dialog::InputDialog::new("Move camp", "Move camp to:".into(), self.history_input(last, 50, mc_valise::History::MOVE_CAMP), |this, value, window, cx| {
            this.move_camp_to(value, window, cx);
        }).boxed());
        cx.notify();
    }

    pub(crate) fn move_camp_to(&mut self, host: String, window: &mut Window, cx: &mut Context<Self>) {
        let host = host.trim().to_string();
        // Адреса, що не розбирається, — Move не починається (EN-6.2).
        let machine = self.valise.as_ref().and_then(|valise| valise.machine.clone());
        if let Err(err) = crate::camp::Camp::of(machine.as_deref(), &host) {
            self.modals.error(err);
            cx.notify();
            return;
        }
        let camp = match crate::camp::Camp::of(machine.as_deref(), &host) {
            Ok(camp) => camp,
            Err(err) => {
                self.modals.error(err);
                cx.notify();
                return;
            }
        };
        self.camp_history.retain(|h| *h != host);
        self.camp_history.push(host.clone());
        // Move несе каталоги панелей у новий табір; валіза та сама.
        let pending = crate::link::Pending::dirs([Side::Left, Side::Right].map(|side| self.list(side).cwd.clone()));
        let destination = crate::link::Destination { camp, valise: crate::link::NewValise::Same, take: mc_session::Take::New, pending };
        // У валізу її пише OK діалогу, як історію будь-якого поля (B-019).
        self.relocate_start(Relocation::Move { host, destination }, window, cx);
    }

    /// Переїзд починається із закриття сесії (P-13.4): Code screens,
    /// «Still running», потім сам переїзд (`relocate`).
    pub(crate) fn relocate_start(&mut self, relocation: Relocation, window: &mut Window, cx: &mut Context<Self>) {
        self.quit = Some(crate::dialogs::Quitting::relocate(relocation));
        self.quit_now(window, cx);
    }

    /// Сесію закрито (чи лишено через Keep): вікно — в новий табір (P-13.3)
    /// одним входом (TS-10.2).
    pub(crate) fn relocate(&mut self, relocation: Relocation, keep: bool, _window: &mut Window, cx: &mut Context<Self>) {
        // Точка повернення — у стару валізу.
        if let Some(point) = self.write_return_point() {
            cx.spawn(async move |_, _| point.await).detach();
        }
        let leave = if keep { crate::link::Leave::Keep } else { crate::link::Leave::Close };
        self.enter_camp(relocation.destination(), leave, cx);
    }

    /// Усе, що жило в старій сесії, — геть: shells, стеження, Code screens,
    /// розпакування. Повертає відкриті файли (шлях, чи в редакторі).
    pub(crate) fn reset_session_state(&mut self, cx: &mut Context<Self>) -> Vec<(mc_vfs::VfsPath, bool)> {
        // Вихід, розпочатий у старому світі, у новому не доводиться
        // (SPEC transitions TS-2.1), як і в `quit_cmd`.
        self.quit = None;
        // Новий світ: діалоги старого — геть, і в стеку, і відкладені; кінець
        // `Dismissed`, продовження нічого не робить із сесією (TS-2.2).
        // Діалоги вікна (з'єднання, валізи, повідомлення) лишаються.
        for ticket in self.modals.next_world() {
            self.dismiss(ticket, cx);
        }
        // Усе, що жило в сесії, — разом (OP-6.1): Runs, Main log, операції,
        // стеження, копії; питання, відповісти на які вже нікуди (SC-1.2), —
        // зі стеку модалок.
        for ticket in self.session.reset() {
            self.dismiss(ticket, cx);
        }
        // Prompt — вікна: доповнення й питання знімаються, рядок і історія
        // лишаються (EN-11.4).
        self.prompt.session_reset();
        // Панелі: каталог і лістинг лишаються; переходи, стеження й курсор
        // після завантаження — геть (EN-13.3). Відпущений перехід знімає й
        // свій typeahead.
        for side in [Side::Left, Side::Right] {
            self.content_mut(side).session_reset();
        }
        self.lsp_reset(cx);
        let files = self.open_files();
        // Екрани — лише з локальними наслідками (OP-6.4): репліки документів
        // лишаються в сесії для підхоплення (`relocate` з Keep), тож
        // `Document.close` не кличеться. Позначки відновлених чернеток
        // (codeReview261002 #46) — поле екрана, зникають разом з ним.
        self.drop_all_screens(cx);
        cx.notify();
        files
    }

    /// Відкриті файли екранів: шлях і чи в редакторі.
    pub(crate) fn open_files(&self) -> Vec<(mc_vfs::VfsPath, bool)> {
        self.all_screens()
            .filter_map(|screen| match screen {
                crate::screens::Screen::File(file) => file.named().map(|path| (path.clone(), file.mode() == crate::views::FileMode::Edit)),
                _ => None,
            })
            .collect()
    }

    /// Що працює в сесії (P-13.4, SH-14.5): Runs і файлові операції.
    fn running_shells(&self, _cx: &Context<Self>) -> Vec<String> {
        let mut running = self.running_runs(COLS);
        if self.link.gone() {
            return running;
        }
        // Файлові операції — теж (B-016): Close в Opsbox їх скасовує, тож
        // закрити вікно мовчки посеред копіювання не можна.
        for op in &self.session.ops {
            let text = if op.background { format!("{} (background)", op.label) } else { format!("{} (in progress)", op.state.kind.title()) };
            running.push(mc_text::truncate_right(&text, COLS));
        }
        running
    }

    /// Перший крок закриття сесії (P-13.4, bigjob screen-cache EK-4.2): якщо
    /// в shells щось працює — питання. `false` — закриття чекає відповіді.
    pub(crate) fn session_close_confirmed(&mut self, cx: &mut Context<Self>) -> bool {
        let running = self.running_shells(cx);
        if running.is_empty() {
            return true;
        }
        let title = match self.quit.as_ref().and_then(|quit| quit.relocation.as_ref()) {
            Some(Relocation::Switch { name, .. }) => format!("Switch to \"{name}\""),
            Some(Relocation::Move { host, .. }) => format!("Move camp to {}", if host.is_empty() { "localhost" } else { host }),
            Some(Relocation::Pickup { label, .. }) => format!("Pick up \"{label}\""),
            None => "Close window".to_string(),
        };
        let mut text = String::from("Still running in this window:");
        for line in running {
            text.push_str("\n  ");
            text.push_str(&line);
        }
        // Keep — і на хрестику: лишену сесію можна підхопити (S-6.1).
        let buttons: &'static [&'static str] = &["&Close", "&Keep", "C&ancel"];
        self.modals.show(crate::query::QueryDialog::new(Box::leak(title.into_boxed_str()), text, buttons, 2, false, move |this, answer, window, cx| {
            this.answer_close_session(answer, window, cx);
        }).boxed());
        cx.notify();
        false
    }

    /// Відповідь на «Still running»: Close — закрити й перейти, Keep — стара
    /// сесія працює далі без вікна, а вікно переходить, Cancel — лишитися.
    pub(crate) fn answer_close_session(&mut self, answer: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let keep = answer == Some(1);
        match answer {
            Some(0) => self.quit_answered(Some(false), window, cx),
            _ if keep => self.quit_answered(Some(true), window, cx),
            _ => self.quit = None,
        }
    }
}

impl ValisesDialog {
    /// Кнопка за номером у [`BUTTONS`].
    fn button(&mut self, button: usize, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        self.sync();
        match button {
            0 => {
                let Some(name) = self.current().map(|row| row.name.clone()) else { return DialogKey::Taken };
                let new = if self.default.as_deref() == Some(name.as_str()) { None } else { Some(name) };
                self.default = new.clone();
                cx.after(move |shell, _, cx| shell.valise_set_default(new, cx));
                DialogKey::Taken
            }
            1 if self.current().is_some() => {
                self.end = ValisesEnd::Rename;
                DialogKey::Done
            }
            2 if self.current().is_some() => {
                self.end = ValisesEnd::Remove;
                DialogKey::Done
            }
            3 => {
                if let Some(id) = self.visible().get(self.selected).and_then(|row| row.id.clone()) {
                    let ticket = cx.ticket;
                    cx.after(move |shell, window, cx| shell.valise_sessions(ticket, id, window, cx));
                }
                DialogKey::Taken
            }
            _ => DialogKey::Taken,
        }
    }
}

impl crate::dialog::Dialog for ValisesDialog {
    fn context(&self) -> &'static str {
        "valises"
    }

    /// Кнопок скасування нема: Esc — `Cancelled`. Set default і Sessions
    /// лишають діалог.
    fn widgets(&self) -> Vec<Widget> {
        let mut widgets = vec![Widget::list(V_LIST), Widget::labeled_field(V_FILTER, "")];
        widgets.extend(BUTTONS.iter().enumerate().map(|(i, label)| {
            let button = Widget::button(V_BUTTON + i, *label);
            if i == 0 || i == 3 { button.stays() } else { button }
        }));
        widgets
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        (id == V_FILTER).then_some(&mut self.filter)
    }

    /// Список: стрілки, Enter (Shift+Enter — нове вікно), а набір іде в
    /// поле Filter/New — і зі списку. Alt+літера — кнопкам, базі.
    fn key(&mut self, keystroke: &gpui::Keystroke, _: &mut crate::dialog::DialogCx) -> DialogKey {
        self.sync();
        let m = &keystroke.modifiers;
        match keystroke.key.as_str() {
            _ if m.alt => return DialogKey::Pass,
            "up" => self.selected = self.selected.saturating_sub(1),
            "down" => self.selected += 1,
            "pageup" => self.selected = self.selected.saturating_sub(LIST_ROWS - 1),
            "pagedown" => self.selected += LIST_ROWS - 1,
            "enter" => {
                self.end = ValisesEnd::Choose(m.shift);
                return DialogKey::Done;
            }
            _ => {
                if !self.filter.handle_key(keystroke) {
                    return DialogKey::Pass;
                }
                self.sync();
            }
        }
        self.clamp();
        DialogKey::Taken
    }

    /// Enter на списку чи в полі — switch valise.
    fn action(&mut self, action: &dyn gpui::Action, _: &mut crate::dialog::DialogCx) -> DialogKey {
        self.sync();
        if action.as_any().is::<DialogOk>() {
            self.end = ValisesEnd::Choose(false);
            return DialogKey::Done;
        }
        DialogKey::Pass
    }

    fn pressed(&mut self, id: WidgetId, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        self.button(id - V_BUTTON, cx)
    }

    fn click_row(&mut self, index: usize, clicks: usize, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        cx.set_focus(V_LIST);
        self.sync();
        self.selected = index;
        self.clamp();
        if clicks >= 2 {
            self.end = ValisesEnd::Choose(false);
            return DialogKey::Done;
        }
        DialogKey::Taken
    }

    fn wheel(&mut self, _: usize, up: bool, _: &mut crate::dialog::DialogCx) -> DialogKey {
        self.sync();
        self.selected = if up { self.selected.saturating_sub(1) } else { self.selected + 1 };
        self.clamp();
        DialogKey::Taken
    }

    fn render(&self, rcx: &crate::dialog::RenderCx) -> crate::dialog::DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let width = (COLS - 6).min(rcx.columns.saturating_sub(6)).max(20);
        let list_cols = width + 2;
        let mut texts: Vec<String> = self
            .visible()
            .iter()
            .map(|row| {
                let mut name = match &row.pointer {
                    Some(target) => format!("{} -> {target}", row.name),
                    None => row.name.clone(),
                };
                if !row.camp.is_empty() {
                    name.push_str(&format!(" @{}", row.camp));
                }
                let default = if self.default.as_deref() == Some(row.name.as_str()) { "✓" } else { " " };
                // ○ — є покинуті сесії (S-4.3), ● — сесії з вікном.
                let live = if row.id.as_ref().is_some_and(|id| self.abandoned.contains(id)) {
                    "○"
                } else if row.id.as_ref().is_some_and(|id| self.live.contains(id)) {
                    "●"
                } else if row.dead {
                    "✗"
                } else {
                    " "
                };
                let name = mc_text::truncate_middle(&name, list_cols.saturating_sub(8));
                format!(" {}{default} {live}", pad_right(&name, list_cols.saturating_sub(7)))
            })
            .collect();
        if let Some(text) = self.create() {
            texts.push(format!(" Create \"{text}\""));
        }
        let on_list = rcx.focused(V_LIST);
        let list_style = if on_list { theme.listbox_focus } else { theme.dialog_focus };
        // Фільтр щойно змінився — вибір уже на першому рядку.
        let (top, selected) = if self.filter.value() != self.filter_seen { (0, 0) } else { (self.top, self.selected) };
        let list = mc_widget::listbox_rows(&texts, top, selected, LIST_ROWS, list_cols, theme.dialog, list_style, m);
        // Літери зі списку теж ідуть у поле: курсор у ньому — і з фокусом на списку.
        let typing = on_list || rcx.focused(V_FILTER);
        let filter = rcx.input(self.filter.render_field(self.filter.style(&theme), m, width.saturating_sub(12), typing), V_FILTER);
        let buttons: Vec<WidgetId> = (0..BUTTONS.len()).map(|i| V_BUTTON + i).collect();
        let body = div()
            .flex()
            .flex_col()
            .child(rcx.wheel(div().ml(-m.cell_width).child(list), 0))
            .child(mc_widget::separator(width, theme.dialog, m))
            .child(div().flex().child(rcx.text("Filter/New: ".into(), theme.dialog, None)).child(filter))
            .child(mc_widget::separator(width, theme.dialog, m))
            .child(rcx.button_row(&buttons, width, &theme))
            .into_any_element();
        crate::dialog::DialogView::new("Valises", width, body).at(crate::dialog::Place::Center)
    }

    fn finish(self: Box<Self>, end: crate::dialog::DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        if end != crate::dialog::DialogEnd::Done {
            return;
        }
        match self.end {
            ValisesEnd::Choose(new_window) => shell.valises_choose(*self, new_window, window, cx),
            ValisesEnd::Rename => shell.valise_rename_start(*self, cx),
            ValisesEnd::Remove => shell.valise_remove_start(*self, cx),
        }
    }

    crate::dialog::dialog_any!();
}
