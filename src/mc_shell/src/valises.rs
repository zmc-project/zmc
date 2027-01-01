//! Вікно валіз і проєктів (doc/SPEC-zmc.md §30 P-13.2, §31 A-7.2), Move camp
//! (P-13.5), переїзд вікна в інший табір (P-13.3) і закриття сесії (P-13.4).

use mc_valise::NewValise;
use mc_widget::Input;

use super::*;
use crate::dialog::DialogKey;
use crate::dialog_base::{Widget, WidgetId};

/// Рядків списків.
const LIST_ROWS: usize = 12;
/// Ширина діалогу разом із рамкою й відступами.
pub(crate) const COLS: usize = 60;
/// Ширина колонки валіз; решта — колонка проєктів (P-13.2).
const VALISE_COLS: usize = 27;
/// Номер рядка проєкту для кліку: рядки валіз — з нуля, проєктів — звідси.
const PROJECT_ROW: usize = 1 << 20;

/// Колонка вікна, у якій фокус: від неї — клавіші списку й рядок кнопок.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Column {
    Valises,
    Projects,
}

type Buttons = [&'static [&'static str]; 2];

/// Розділ keymap колонки проєктів поточної валізи.
const PROJECT_KEYS: &str = "projects";
const NEW_PROJECT: &str = "New &project";
const SESSIONS: &str = "&Sessions";
const EDIT: &str = "&Edit";
const REMOVE_PROJECT: &str = "Re&move";
/// Кнопки колонки валіз двома рядками; перша — типова (P-13.2). `New project`
/// і `Sessions` видно не завжди, тож вони останні у своїх рядках: решта не
/// зсувається, коли плашка йде по списку.
const VALISE_BUTTONS: Buttons = [&["S&witch", "&New valise", NEW_PROJECT], &["Set &default", "&Rename", "Re&move", SESSIONS]];
/// Кнопки колонки проєктів (A-7.2): Switch — типова, як і в колонці валіз;
/// клавішу названо на кнопці, як у Find file MC.
const PROJECT_BUTTONS: Buttons = [&["S&witch", EDIT, REMOVE_PROJECT], &[]];
/// Віджети — лише кнопки колонки у фокусі: списки фокуса не беруть, їхні
/// клавіші діють завжди, як у hotlist (I-11.11a). Номери колонок різні, тож
/// кнопка іншої колонки, натиснута старим кліком, не плутається з цією.
const V_BUTTON: WidgetId = 1;
const P_BUTTON: WidgetId = 21;

impl Column {
    fn buttons(self) -> &'static Buttons {
        match self {
            Column::Valises => &VALISE_BUTTONS,
            Column::Projects => &PROJECT_BUTTONS,
        }
    }

    /// Номер кнопки з підписом `label` у цій колонці.
    fn button_id(self, label: &str) -> WidgetId {
        let first = if self == Column::Valises { V_BUTTON } else { P_BUTTON };
        first + self.buttons().iter().copied().flatten().position(|known| *known == label).unwrap_or(0)
    }

    /// Підпис кнопки `label` на екрані: з клавішею, якою її команда діє в цій
    /// колонці, — з keymap, а не з коду.
    fn caption(self, label: &str) -> String {
        let command = match (self, label) {
            (Column::Projects, EDIT) => "Edit",
            (Column::Projects, REMOVE_PROJECT) => "Delete",
            _ => return label.to_string(),
        };
        crate::keyplace::section_key(PROJECT_KEYS, command).map_or_else(|| label.to_string(), |key| format!("{label} - {key}"))
    }

    /// Типова кнопка — перша.
    fn default_id(self) -> WidgetId {
        self.button_id(self.buttons()[0][0])
    }

    fn label(self, id: WidgetId) -> Option<&'static str> {
        self.buttons().iter().copied().flatten().copied().find(|label| self.button_id(label) == id)
    }
}

/// Що показати, відкриваючи вікно.
pub(crate) enum Show {
    /// Колонка проєктів з курсором на рядку; `None` — на поточному проєкті.
    Projects(Option<usize>),
    /// Те саме для Alt-F12 без поточного проєкту: людина прийшла по chats, тож
    /// вибраний чи створений проєкт їх відкриває (PJ-2.1).
    Chats,
    /// Колонка валіз з плашкою на валізі; `None` — на поточній (P-13.2).
    Valise(Option<String>),
}

pub(crate) struct ValiseRow {
    name: String,
    /// Ціль поінтера.
    pointer: Option<String>,
    /// Заданий default camp (лише в локальних валіз — поінтер без мережі не
    /// прочитати).
    camp: String,
    id: Option<String>,
    dead: bool,
    /// Проєкти валізи, як їх побачила людина: рядок — проєкт за назвою, а не
    /// за номером, який інше вікно могло змінити (R-40). `None` — поінтера ще
    /// не відкривали, і що в ньому, невідомо.
    projects: Option<Vec<mc_valise::agents::Project>>,
}

pub(crate) struct ValisesDialog {
    rows: Vec<ValiseRow>,
    selected: usize,
    top: usize,
    default: Option<String>,
    /// Валіза, з якою вікно тримає сесію (R-168): `✓`.
    current: Option<String>,
    /// Валізи з сесіями в локальному таборі (приходять із запиту).
    live: Vec<String>,
    /// Валізи покинутих сесій локального табору, по запису на сесію (S-4.3).
    abandoned: Vec<String>,
    /// Рядок валізи, чиї проєкти праворуч: курсор `p_selected` — по них.
    p_of: usize,
    p_selected: usize,
    p_top: usize,
    column: Column,
    /// Після вибору проєкту — його chats (`Show::Chats`).
    chats: bool,
    end: ValisesEnd,
}

/// Чим скінчилось вікно валіз і проєктів.
#[derive(Clone)]
enum ValisesEnd {
    /// Enter — switch valise; Sht-Enter — нове вікно.
    Choose(bool),
    New,
    Rename,
    Remove,
    /// Проєкт валізи під плашкою стає поточним (PJ-1.3); валіза інша —
    /// спершу вікно переходить у неї (A-7.2).
    Project(String),
    ProjectNew,
    ProjectEdit(String),
    ProjectRemove(String),
}

/// Курсор `selected` списку з `len` рядків, `top` — перший видимий.
fn clamp_list(selected: &mut usize, top: &mut usize, len: usize) {
    *selected = (*selected).min(len.saturating_sub(1));
    if *selected < *top {
        *top = *selected;
    }
    if *selected >= *top + LIST_ROWS {
        *top = *selected + 1 - LIST_ROWS;
    }
}

impl ValisesDialog {
    fn clamp(&mut self) {
        clamp_list(&mut self.selected, &mut self.top, self.rows.len());
        // Плашка пішла на іншу валізу — праворуч уже її проєкти.
        if self.p_of != self.selected {
            (self.p_of, self.p_selected, self.p_top) = (self.selected, 0, 0);
        }
        let len = self.projects().len();
        clamp_list(&mut self.p_selected, &mut self.p_top, len);
    }

    /// Проєкти валізи під плашкою; невідомі — порожньо.
    fn projects(&self) -> &[mc_valise::agents::Project] {
        self.current().and_then(|row| row.projects.as_deref()).unwrap_or_default()
    }

    /// Плашка на поточній валізі (P-13.2): правити, прибирати й створювати
    /// проєкти можна лише в ній — їхні каталоги й chats на хості її табору.
    fn own(&self) -> bool {
        self.current().is_some_and(|row| self.current.as_ref() == Some(&row.name))
    }

    fn current(&self) -> Option<&ValiseRow> {
        self.rows.get(self.selected)
    }

    /// Покинуті сесії валізи під плашкою.
    fn abandoned_here(&self) -> usize {
        let id = self.current().and_then(|row| row.id.as_ref());
        id.map_or(0, |id| self.abandoned.iter().filter(|known| *known == id).count())
    }

    /// Чи видно кнопку `label`: дії над проєктами, крім Switch, — лише на
    /// поточній валізі; `Sessions` — лише коли є покинуті сесії.
    fn shows(&self, label: &str) -> bool {
        match label {
            NEW_PROJECT => self.own(),
            EDIT | REMOVE_PROJECT if self.column == Column::Projects => self.own(),
            SESSIONS => self.abandoned_here() > 0,
            _ => true,
        }
    }

    /// Проєкт під курсором колонки проєктів.
    fn current_project(&self) -> Option<String> {
        self.projects().get(self.p_selected).map(|project| project.name.clone())
    }

    /// Фокус — у колонку `column`, на її типову кнопку.
    fn focus(&mut self, column: Column, cx: &mut crate::dialog::DialogCx) {
        self.column = column;
        cx.set_focus(column.default_id());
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
/// Бінарник — той, що стоїть на диску за шляхом цього: після оновлення пакета
/// там уже нова збірка, і її ж збірки `ensure`, який вона запустить (P-5.5,
/// DR-389). Свій бінарник уже `… (deleted)` — шлях без цього суфікса.
fn spawn_window(name: &str) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt as _;
    let exe = mc_paths::install::exe().ok_or_else(|| std::io::Error::other("cannot find the zmc binary"))?;
    let mut command = std::process::Command::new(exe);
    if let Some(arg0) = std::env::args_os().next() {
        command.arg0(arg0);
    }
    command.arg("-u").arg(name).stdin(std::process::Stdio::null());
    mc_paths::process::spawn_detached(&mut command)
}

impl McShell {
    /// `ValiseList` (Alt-F9): вікно валіз і проєктів, фокус — на поточному
    /// проєкті, а без проєктів — на валізах (P-13.2).
    pub(crate) fn valise_list(&mut self, _: &ValiseList, window: &mut Window, cx: &mut Context<Self>) {
        self.valise_list_at(Show::Projects(None), window, cx);
    }

    /// Вікно валіз і проєктів: валізи ліворуч — поточна першою, праворуч —
    /// проєкти валізи під плашкою; `show` — колонка у фокусі й рядок у ній.
    pub(crate) fn valise_list_at(&mut self, show: Show, window: &mut Window, cx: &mut Context<Self>) {
        let list = mc_valise::ValiseList::load();
        let dir = mc_valise::valises_dir().fs_path().to_path_buf();
        let entries = mc_valise::list_in(&dir);
        let mut names: Vec<String> = entries.iter().map(|entry| entry.name.clone()).collect();
        list.order(&mut names);
        // Поточна — валіза, з якою вікно тримає сесію (R-168): після
        // невдалого переходу валіза вікна без сесії поточною не є, і Enter
        // на ній повторює Switch.
        if let Some(current) = self.held_valise_name().map(str::to_string)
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
                // Поточна — з вікна: щойно змінене в ньому ще може йти на диск.
                let own = self.held_valise_name() == Some(entry.name.as_str());
                let projects = if own { Some(self.projects.clone()) } else { mc_valise::read_projects(&dir, &entry) };
                let dead = list.is_dead(&entry.name) || entry.pointer.as_deref().is_some_and(|t| mc_valise::remote_target(t).is_none());
                ValiseRow {
                    camp: conf.as_ref().map(|c| c.camp.clone()).unwrap_or_default(),
                    id: conf.map(|c| c.id),
                    pointer: entry.pointer,
                    name: entry.name,
                    dead,
                    projects,
                }
            })
            .collect();
        let select = match &show {
            Show::Valise(select) => select.clone(),
            Show::Projects(_) | Show::Chats => None,
        };
        let selected = select
            .and_then(|name| rows.iter().position(|row| row.name == name))
            .unwrap_or(0);
        // Проєктів нема (без валізи — теж, O-8.2a) — фокус на валізах: у
        // порожній колонці стрілкам нема по чому ходити (DR-518).
        let chats = matches!(show, Show::Chats);
        let at = match show {
            Show::Projects(at) => Some(at),
            Show::Chats => Some(None),
            Show::Valise(_) => None,
        };
        let (column, p_selected) = match at {
            Some(at) if self.held_valise_name().is_some() && !self.projects.is_empty() => {
                let current = self.current_project().and_then(|current| self.projects.iter().position(|p| p.name == current.name));
                (Column::Projects, at.or(current).unwrap_or(0))
            }
            _ => (Column::Valises, 0),
        };
        let mut dialog = ValisesDialog {
            rows,
            selected,
            top: 0,
            default: list.default_valise().map(str::to_string),
            current: self.held_valise_name().map(str::to_string),
            live: Vec::new(),
            abandoned: Vec::new(),
            p_of: selected,
            p_selected,
            p_top: 0,
            column,
            chats,
            end: ValisesEnd::Choose(false),
        };
        dialog.clamp();
        // Valises — діалог вікна: переживає зміну сесії (TS-2.2).
        let dialog = self.show_window_dialog(dialog);
        cx.notify();
        // Стан lscode проєктів — у рядку під списками (LC-4.4).
        self.projects_lscode_states(window, cx);
        // Сесії — з локального табору, без мережі (P-13.2).
        cx.spawn(async move |this, cx| {
            // Сесії табору (S-4.3); старий Opsbox — лише розпаковані валізи.
            // Рядок про них — підказка: збій дає ту саму підказку, що й старий
            // Opsbox (R-219).
            let (live, abandoned) = match crate::pickup::local_camp_sessions().await {
                Ok(Some(rows)) => (
                    rows.iter().map(|row| row.valise.clone()).collect(),
                    rows.iter().filter(|row| !row.held).map(|row| row.valise.clone()).collect(),
                ),
                Ok(None) | Err(_) => (mc_session::valise::local_unpacked().await, Vec::new()),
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

    /// Switch (Enter) — switch valise у цьому вікні, Sht-Enter — нове
    /// вікно (P-13.2).
    fn valises_choose(&mut self, dialog: ValisesDialog, new_window: bool, cx: &mut Context<Self>) {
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
        } else if self.held_valise_name() != Some(name.as_str()) {
            self.switch_valise(name, None, cx);
        }
        cx.notify();
    }

    /// Switch на проєкті (A-7.2): у поточній валізі він просто стає поточним,
    /// а в іншу вікно спершу переходить.
    fn valises_project(&mut self, dialog: ValisesDialog, project: String, window: &mut Window, cx: &mut Context<Self>) {
        let chats = dialog.chats;
        match dialog.current().map(|row| row.name.clone()) {
            Some(valise) if self.held_valise_name() != Some(valise.as_str()) => self.switch_valise(valise, Some(crate::link::ProjectPick { name: project, chats }), cx),
            _ => self.project_chosen(project, chats, window, cx),
        }
    }

    /// Switch valise (TS-10.1): спершу валіза — «Opening valise…» іде перед
    /// питаннями закриття; не відкрилась — вікно лишається у своїй сесії.
    /// Табір — default camp валізи. `project` — проєкт, вибраний у ній.
    pub(crate) fn switch_valise(&mut self, name: String, project: Option<crate::link::ProjectPick>, cx: &mut Context<Self>) {
        self.read_valise(name.clone(), move |this, opened, cx| match opened.camp() {
            Ok(camp) => {
                let destination = crate::link::Destination { camp, valise: crate::link::NewValise::Replace(Some(Box::new(opened))), take: mc_session::Take::New, pending: crate::link::Pending::project(project) };
                this.with_window(move |this, window, cx| this.relocate_start(Relocation::Switch { name, destination }, window, cx), cx);
            }
            Err(err) => this.valise_failed(&name, format!("Cannot open valise {name}\n{err}"), cx),
        }, |_, _| {}, cx);
    }

    /// `New valise`: назва нової валізи в піддіалозі; Esc і порожня назва —
    /// назад до списку (P-13.2).
    fn valise_new_start(&mut self, cx: &mut Context<Self>) {
        let dialog = crate::input_dialog::InputDialog::new("New valise", "Name (valise, host:valise or ptr->host:valise):".into(), Input::new(String::new(), 40), |this, text, window, cx| {
            let text = text.trim().to_string();
            if text.is_empty() {
                this.valise_list_at(Show::Valise(None), window, cx);
            } else {
                this.valise_create(&text, window, cx);
            }
        })
        .on_cancel(|this, window, cx| this.valise_list_at(Show::Valise(None), window, cx));
        self.modals.show(dialog.boxed());
        cx.notify();
    }

    /// Нова валіза з піддіалогу New: `valise`, `host:valise` — тут;
    /// `ptr->host:valise` — поінтер, а на `host` валіза створюється, якщо її
    /// там нема. Створено — список валіз з курсором на ній: Enter — switch,
    /// Sht-Enter — нове вікно, як для будь-якої іншої.
    fn valise_create(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        // Адресу табору розбирає той самий `Camp::of`, що й Switch: валіза з
        // адресою, яка ніколи не розбереться, не створюється (R-106).
        let new = NewValise::parse(text).and_then(|new| {
            match &new {
                NewValise::Local { camp, .. } => crate::camp::Camp::of(None, camp),
                NewValise::Pointer { machine, .. } => crate::camp::Camp::of(Some(machine), ""),
            }?;
            Ok(new)
        });
        let new = match new {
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
                    point.panels = [Side::Left, Side::Right].map(|side| self.panel_point(side));
                    seed.push((mc_valise::files::LEFTOFF, point.render().into_bytes()));
                }
                mc_valise::create_in(&dir, name, camp, &seed).map(|_| ()).map_err(|err| format!("Cannot create valise {name}\n{err}"))
            }
            // Поінтер — лише після того, як валіза на тій машині є (R-238):
            // невдача там не лишає мертвого запису, і Create можна повторити.
            NewValise::Pointer { ptr, .. } if dir.join(ptr).symlink_metadata().is_ok() => Err(format!("Cannot create pointer {ptr}\n{}", std::io::Error::from(std::io::ErrorKind::AlreadyExists))),
            NewValise::Pointer { .. } => Ok(()),
        };
        if let Err(err) = created {
            self.modals.error(err);
            cx.notify();
            return;
        }
        let entry = new.entry().to_string();
        match new {
            // Валізи на тій машині ще нема — створити, а потім відкривати.
            NewValise::Pointer { ptr, machine, name } => {
                let questions = self.ssh_questions(cx);
                cx.spawn_in(window, async move |this, cx| {
                    let made = crate::valise_origin::Origin::open(&machine, &name, true, &questions).await;
                    let made = made.and_then(|_| mc_valise::create_pointer_in(&dir, &ptr, &machine, &name).map_err(|err| format!("Cannot create pointer {ptr}\n{err}")));
                    this.update_in(cx, |this, window, cx| match made {
                        Ok(_) => this.valise_list_at(Show::Valise(Some(entry)), window, cx),
                        Err(err) => {
                            this.modals.error(format!("Cannot create valise {name} on {machine}\n{err}"));
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
            }
            NewValise::Local { .. } => self.valise_list_at(Show::Valise(Some(entry)), window, cx),
        }
    }

    fn open_valise_window(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Err(err) = spawn_window(name) {
            self.modals.error(format!("Cannot open valise {name}\n{err}"));
            cx.notify();
        }
    }

    /// `Set default`: валіза за замовчуванням — `new`, `None` — зняти (P-10.6).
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
            // Табору нема — сесій нема; табір відповів помилкою — не «нема»
            // (SO-1.10, CE-4.6).
            let listed = crate::pickup::local_camp_sessions().await;
            let failed = listed.as_ref().err().cloned();
            let rows: Vec<_> = listed
                .ok()
                .flatten()
                .unwrap_or_default()
                .into_iter()
                // Без ідентифікатора (поінтер, якого ще не відкривали) сесій
                // валізи нема: порожнє поле в сесій без валізи — не збіг (R-116).
                .filter(|row| !id.is_empty() && row.valise == id)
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
                    if let Some(err) = failed {
                        this.notice(format!("Cannot list the sessions of the camp: {err}"), cx);
                    } else if rows.is_empty() {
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
        // Поточна — валіза сесії вікна, а не валіза вікна без сесії (P-13.2,
        // R-485).
        if self.held_valise_name() == Some(row.name.as_str()) {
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
            self.valise_list_at(Show::Valise(Some(old)), window, cx);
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
        self.valise_list_at(Show::Valise(Some(new)), window, cx);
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
        self.valise_list_at(Show::Valise(None), window, cx);
    }

    /// `MoveCamp` (Alt-F6): рядок хоста з попереднім значенням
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
        let machine = self.binding.valise().and_then(|valise| valise.machine.clone());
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
        // Move несе каталоги панелей у новий табір, але сам нікуди, крім
        // нього, не підключається; валіза та сама. Валіза,
        // що ще не стартувала, приносить своє місце точкою повернення
        // (WB-1.3, R-30).
        let pending = self.carry_panels().moved_to(&camp);
        let destination = crate::link::Destination { camp, valise: crate::link::NewValise::Same, take: mc_session::Take::New, pending };
        // У валізу її пише OK діалогу, як історію будь-якого поля (B-019).
        self.relocate_start(Relocation::Move { host, destination }, window, cx);
    }

    /// Переїзд починається із закриття сесії (P-13.4): те саме питання,
    /// що й вихід (PRD §36.3.3), потім сам переїзд (`relocate`).
    pub(crate) fn relocate_start(&mut self, relocation: Relocation, window: &mut Window, cx: &mut Context<Self>) {
        self.quit = Some(crate::dialogs::Quitting::relocate(relocation, self.debts.mark()));
        self.quit_assess(true, window, cx);
    }

    /// Сесію закрито (чи лишено через Keep): вікно — в новий табір (P-13.3)
    /// одним входом (TS-10.2).
    pub(crate) fn relocate(&mut self, relocation: Relocation, keep: bool, _window: &mut Window, cx: &mut Context<Self>) {
        // Точка повернення — у стару валізу.
        // Справа, яку вікно доводить до кінця (quit-debts QD-1.3).
        if let Some(point) = self.write_return_point() {
            self.debts.owe(point, cx);
        }
        let leave = if keep { crate::link::Leave::Keep } else { crate::link::Leave::Close };
        self.enter_camp(relocation.destination(), leave, cx);
    }

    /// Усе, що жило в старій сесії, — геть: shells, стеження, Code screens,
    /// розпакування.
    pub(crate) fn reset_session_state(&mut self, cx: &mut Context<Self>) {
        // Вихід, розпочатий у старому світі, у новому не доводиться
        // (SPEC transitions TS-2.1), як і в `quit_cmd`.
        self.quit_cancel();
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
        // Поточна валіза пішла разом із сесією (WB-1.2).
        self.binding.session_gone();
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
        self.trail = Default::default();
        // Екрани — лише з локальними наслідками (OP-6.4): репліки документів
        // лишаються в сесії для підхоплення (`relocate` з Keep), тож
        // `Document.close` не кличеться. Позначки відновлених чернеток
        // (codeReview261002 #46) — поле екрана, зникають разом з ним.
        self.drop_all_screens(cx);
        cx.notify();
    }

    /// Що працює в сесії (P-13.4, SH-14.5): Runs і файлові операції.
    pub(crate) fn running_shells(&self) -> Vec<String> {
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
}

impl ValisesDialog {
    /// Кнопка з підписом `label` колонки у фокусі (P-13.2, A-7.2).
    fn button(&mut self, label: &str, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        if self.column == Column::Projects {
            return self.project_button(label);
        }
        match label {
            "S&witch" if self.current().is_some() => {
                self.end = ValisesEnd::Choose(false);
                DialogKey::Done
            }
            "&New valise" => {
                self.end = ValisesEnd::New;
                DialogKey::Done
            }
            NEW_PROJECT => {
                self.end = ValisesEnd::ProjectNew;
                DialogKey::Done
            }
            "Set &default" => {
                let Some(name) = self.current().map(|row| row.name.clone()) else { return DialogKey::Taken };
                let new = if self.default.as_deref() == Some(name.as_str()) { None } else { Some(name) };
                self.default = new.clone();
                cx.after(move |shell, _, cx| shell.valise_set_default(new, cx));
                DialogKey::Taken
            }
            "&Rename" if self.current().is_some() => {
                self.end = ValisesEnd::Rename;
                DialogKey::Done
            }
            "Re&move" if self.current().is_some() => {
                self.end = ValisesEnd::Remove;
                DialogKey::Done
            }
            SESSIONS => {
                if let Some(row) = self.current() {
                    // Без ідентифікатора (поінтер, якого ще не відкривали) —
                    // сесій цієї валізи тут нема (S-4.3, R-239).
                    let id = row.id.clone().unwrap_or_default();
                    let ticket = cx.ticket;
                    cx.after(move |shell, window, cx| shell.valise_sessions(ticket, id, window, cx));
                }
                DialogKey::Taken
            }
            _ => DialogKey::Taken,
        }
    }

    /// Кнопки колонки проєктів: Switch — проєкт стає поточним; Edit і
    /// Remove закривають вікно і повертають до нього після відповіді (PJ-3.2).
    fn project_button(&mut self, label: &str) -> DialogKey {
        // Клавіша приходить і тоді, коли її кнопки не видно.
        if !self.shows(label) {
            return DialogKey::Taken;
        }
        let Some(name) = self.current_project() else { return DialogKey::Taken };
        self.end = match label {
            "S&witch" => ValisesEnd::Project(name),
            EDIT => ValisesEnd::ProjectEdit(name),
            REMOVE_PROJECT => ValisesEnd::ProjectRemove(name),
            _ => return DialogKey::Taken,
        };
        DialogKey::Done
    }

    /// Рядок під списками: про валізу під курсором — куди веде поінтер і
    /// default camp, покинуті сесії (сесій з вікном не називає: ці вікна людина й
    /// так бачить); про проєкт — каталог і стан lscode (LC-4.4).
    fn status(&self, shell: &McShell) -> String {
        match self.column {
            Column::Valises => {
                let Some(row) = self.current() else { return String::new() };
                let mut text = row.name.clone();
                if let Some(target) = &row.pointer {
                    text.push_str(&format!(" -> {target}"));
                }
                if !row.camp.is_empty() {
                    text.push_str(&format!(" @{}", row.camp));
                }
                if row.dead {
                    text.push_str(" (unreachable)");
                }
                match self.abandoned_here() {
                    0 => {}
                    1 => text.push_str("   1 abandoned session"),
                    count => text.push_str(&format!("   {count} abandoned sessions")),
                }
                text
            }
            Column::Projects => {
                let Some(row) = self.current() else { return "There are no valises: projects live in a valise".into() };
                if row.projects.is_none() {
                    return format!("\"{}\" was never opened here: its projects are not known yet", row.name);
                }
                let Some(shown) = self.projects().get(self.p_selected) else {
                    return if self.own() { "No projects: \"New project\" makes one".into() } else { "No projects in this valise".into() };
                };
                // Інша валіза — інший табір: ні стану lscode, ні домівки для `~`
                // вікно не знає.
                if !self.own() {
                    return if shown.dir.is_empty() { "(no directory)".into() } else { shown.dir.clone() };
                }
                match shell.projects.iter().find(|p| p.name == shown.name) {
                    Some(p) if p.dir.is_empty() => format!("(no directory)  {}", shell.project_lscode_state(&p.dir)),
                    Some(p) => format!("{}  {}", shell.host_facts().tilde(&std::path::Path::new(&p.dir).into()).display(), shell.project_lscode_state(&p.dir)),
                    None => format!("Project \"{}\" is not in the valise any more", shown.name),
                }
            }
        }
    }
}

impl crate::dialog::Dialog for ValisesDialog {
    /// Клавіші проєктів — лише там, де вони діють: у колонці проєктів
    /// поточної валізи. Так і шпаргалка каже про них саме тоді (KH-3.3).
    fn context(&self) -> &'static str {
        if self.column == Column::Projects && self.own() { PROJECT_KEYS } else { "valises" }
    }

    /// Лише кнопки колонки у фокусі (I-11.11a): вліво-вправо ходять по них,
    /// Enter натискає виділену; типова — перша. Кнопки скасування нема: Esc —
    /// `Cancelled`. Set default і Sessions лишають вікно.
    fn widgets(&self) -> Vec<Widget> {
        let column = self.column;
        column
            .buttons()
            .iter()
            .copied()
            .flatten()
            .filter(|label| self.shows(label))
            .map(|label| {
                let button = Widget::button(column.button_id(label), column.caption(label));
                match *label {
                    "S&witch" => button.default(),
                    "Set &default" | SESSIONS => button.stays(),
                    _ => button,
                }
            })
            .collect()
    }

    fn initial_focus(&self) -> Option<WidgetId> {
        Some(self.column.default_id())
    }

    /// Tab і Sht-Tab — між колонками; `Edit` і `Delete` — кнопки проєкту.
    fn action(&mut self, action: &dyn gpui::Action, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        let any = action.as_any();
        if self.column == Column::Projects {
            if any.is::<Edit>() {
                return self.project_button(EDIT);
            }
            if any.is::<Delete>() {
                return self.project_button(REMOVE_PROJECT);
            }
        }
        if !(any.is::<crate::DialogNext>() || any.is::<crate::DialogPrev>()) {
            return DialogKey::Pass;
        }
        let other = if self.column == Column::Valises { Column::Projects } else { Column::Valises };
        self.focus(other, cx);
        DialogKey::Taken
    }

    /// Клавіші списку колонки у фокусі — за будь-якої виділеної кнопки:
    /// вгору-вниз по рядках; у валіз Sht-Enter — валіза в новому вікні.
    fn key(&mut self, keystroke: &gpui::Keystroke, _: &mut crate::dialog::DialogCx) -> DialogKey {
        let m = &keystroke.modifiers;
        if m.alt || m.control || m.platform {
            return DialogKey::Pass;
        }
        let key = keystroke.key.as_str();
        if key == "enter" && m.shift && self.column == Column::Valises {
            if self.current().is_none() {
                return DialogKey::Taken;
            }
            self.end = ValisesEnd::Choose(true);
            return DialogKey::Done;
        }
        if m.shift {
            return DialogKey::Pass;
        }
        let (selected, len) = match self.column {
            Column::Valises => (&mut self.selected, self.rows.len()),
            Column::Projects => {
                let len = self.projects().len();
                (&mut self.p_selected, len)
            }
        };
        match key {
            "up" => *selected = selected.saturating_sub(1),
            "down" => *selected += 1,
            "pageup" => *selected = selected.saturating_sub(LIST_ROWS - 1),
            "pagedown" => *selected += LIST_ROWS - 1,
            "home" => *selected = 0,
            "end" => *selected = len.saturating_sub(1),
            _ => return DialogKey::Pass,
        }
        self.clamp();
        DialogKey::Taken
    }

    /// Кнопка — Enter на виділеній, літера чи клік; після дії виділення
    /// вертається на типову кнопку колонки (I-11.11a).
    fn pressed(&mut self, id: WidgetId, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        let Some(label) = self.column.label(id) else { return DialogKey::Pass };
        let result = self.button(label, cx);
        cx.set_focus(self.column.default_id());
        result
    }

    /// Клік на рядку переводить фокус у його колонку; подвійний — типова дія.
    fn click_row(&mut self, index: usize, clicks: usize, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        let column = if index >= PROJECT_ROW { Column::Projects } else { Column::Valises };
        match column {
            Column::Valises => self.selected = index,
            Column::Projects => self.p_selected = index - PROJECT_ROW,
        }
        self.clamp();
        self.focus(column, cx);
        if clicks < 2 {
            return DialogKey::Taken;
        }
        self.button(column.buttons()[0][0], cx)
    }

    fn wheel(&mut self, part: usize, up: bool, _: &mut crate::dialog::DialogCx) -> DialogKey {
        let selected = if part == 0 { &mut self.selected } else { &mut self.p_selected };
        *selected = if up { selected.saturating_sub(1) } else { *selected + 1 };
        self.clamp();
        DialogKey::Taken
    }

    fn render(&self, rcx: &crate::dialog::RenderCx) -> crate::dialog::DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let width = (COLS - 6).min(rcx.columns.saturating_sub(6)).max(30);
        // Обидві колонки разом із вертикальною рискою — на ширину списку
        // старого діалогу (`width + 2`, лівий край — під рамкою відступу).
        let left = VALISE_COLS.min(width / 2);
        let right = (width + 2).saturating_sub(left + 1);
        let texts: Vec<String> = self
            .rows
            .iter()
            .map(|row| {
                // ✓ — поточна, ⌂ — за замовчуванням, ✗ — мертвий поінтер.
                let mark = |on: bool, mark: &'static str| if on { mark } else { " " };
                let current = mark(self.current.as_ref() == Some(&row.name), "✓");
                let default = mark(self.default.as_ref() == Some(&row.name), "⌂");
                let dead = mark(row.dead, "✗");
                // Поінтер — `->` за назвою; куди саме, видно в рядку під списками.
                let name = if row.pointer.is_some() { format!("{} ->", row.name) } else { row.name.clone() };
                // Праворуч — порожнє знакомісце: `✗` з іншого шрифту ширший за своє.
                let cols = left.saturating_sub(9);
                format!("{current} {} {default} {dead} ", pad_right(&mc_text::truncate_middle(&name, cols), cols))
            })
            .collect();
        // Плашка одна на обидві колонки, як у MC: у колонці без фокуса її нема.
        let bar_at = |column: Column, selected: usize| if self.column == column { selected } else { usize::MAX };
        let valises = mc_widget::listbox_rows(&texts, self.top, bar_at(Column::Valises, self.selected), LIST_ROWS, left, theme.dialog, theme.listbox_focus, m);
        // Рядки проєктів — свої, щоб клік знав колонку (`PROJECT_ROW`).
        let names: Vec<&str> = self.projects().iter().map(|project| project.name.as_str()).collect();
        let current = rcx.shell.current_project().map(|project| project.name.as_str()).filter(|_| self.own());
        let bar_row = bar_at(Column::Projects, self.p_selected);
        let mut projects = div().flex().flex_col().flex_none();
        for i in 0..LIST_ROWS {
            let index = self.p_top + i;
            let row_style = if index == bar_row && index < names.len() { theme.listbox_focus } else { theme.dialog };
            let name = names.get(index).map(|name| mc_text::truncate_middle(name, right.saturating_sub(4))).unwrap_or_default();
            // Позначка — у своєму знакомісці: гліф іншого шрифту ширший і
            // зсунув би назву.
            let mark = if index < names.len() && current == names.get(index).copied() { "✓" } else { " " };
            let line = div()
                .flex()
                .flex_none()
                .child(div().flex_none().w(m.cell_width))
                .child(rcx.text(mark.into(), row_style, Some(1)))
                .child(rcx.text(format!(" {}", pad_right(&name, right.saturating_sub(3))), row_style, None));
            projects = projects.child(if index < names.len() { rcx.row(line, PROJECT_ROW + index) } else { line.into_any_element() });
        }
        let mut bar = div().flex().flex_col().flex_none();
        for _ in 0..=LIST_ROWS {
            bar = bar.child(rcx.text("│".into(), theme.dialog, None));
        }
        // Чиї проєкти — у заголовку: коли фокус праворуч, плашки ліворуч нема.
        let of = self.current().map_or_else(|| "Projects".to_string(), |row| format!("Projects: {}", row.name));
        let of = mc_text::truncate_middle(&of, right.saturating_sub(2));
        let header = |title: &str, cols: usize| rcx.text(pad_right(&format!(" {title}"), cols), theme.dialog_title, None);
        let column = |head: AnyElement, list: AnyElement| div().flex().flex_col().flex_none().child(head).child(list);
        let lists = div()
            .flex()
            .ml(-m.cell_width)
            .child(column(header("Valises", left), rcx.wheel(valises, 0)))
            .child(bar)
            .child(column(header(&of, right), rcx.wheel(projects, 1)));
        let status = mc_text::truncate_middle(&self.status(rcx.shell), width);
        // Два рядки кнопок колонки у фокусі з одного краю, по центру ширшого;
        // ширина — разом із кнопками, яких зараз не видно.
        let col = self.column;
        let rows = col.buttons().map(|labels| labels.iter().filter(|label| self.shows(label)).map(|label| col.button_id(label)).collect::<Vec<_>>());
        let widest = col
            .buttons()
            .iter()
            .map(|labels| {
                let captions: Vec<(String, bool)> = labels.iter().map(|label| (col.caption(label), col.button_id(label) == col.default_id())).collect();
                mc_widget::buttons_width(&captions.iter().map(|(caption, default)| (caption.as_str(), *default)).collect::<Vec<_>>())
            })
            .max()
            .unwrap_or(0);
        let x = ((width + 6).saturating_sub(widest) / 2).saturating_sub(3);
        let body = div()
            .flex()
            .flex_col()
            .child(lists)
            .child(mc_widget::separator(width, theme.dialog, m))
            .child(rcx.text(pad_right(&status, width), theme.dialog, None))
            .child(mc_widget::separator(width, theme.dialog, m))
            .child(rcx.button_row_at(&rows[0], x, &theme))
            // Рядок є й без кнопок: інакше вікно міняло б висоту на Tab.
            .child(div().flex().flex_none().h(m.line_height).child(rcx.button_row_at(&rows[1], x, &theme)))
            .into_any_element();
        crate::dialog::DialogView::new("Valises", width, body).at(crate::dialog::Place::Center)
    }

    fn finish(self: Box<Self>, end: crate::dialog::DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        if end != crate::dialog::DialogEnd::Done {
            return;
        }
        match self.end.clone() {
            ValisesEnd::Choose(new_window) => shell.valises_choose(*self, new_window, cx),
            ValisesEnd::New => shell.valise_new_start(cx),
            ValisesEnd::Rename => shell.valise_rename_start(*self, cx),
            ValisesEnd::Remove => shell.valise_remove_start(*self, cx),
            ValisesEnd::Project(name) => shell.valises_project(*self, name, window, cx),
            ValisesEnd::ProjectNew => shell.project_edit(None, self.chats, cx),
            ValisesEnd::ProjectEdit(name) => shell.project_edit_named(&name, cx),
            ValisesEnd::ProjectRemove(name) => shell.project_remove_ask(&name, window, cx),
        }
    }

    crate::dialog::dialog_any!();
}
