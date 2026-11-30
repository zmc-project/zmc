//! Підхоплення сесії (bigjob session-pickup): номер вікна, стан вікна в
//! сесії табору, операції після обриву.

use std::rc::Rc;

use super::*;

/// Номер вікна (S-5.3): випадковий, на весь час процесу Pult. Сесія пам'ятає
/// вікно-власника, і вікно, в якого сесію відібрали, не бере її знову. Той
/// самий номер — у ключах запитів (PT-2.13).
pub(crate) fn window_number() -> u64 {
    mc_session::window_number()
}

/// Ім'я машини Pult — для списку сесій (S-2.2).
pub(crate) fn machine_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").map(|name| name.trim().to_string()).unwrap_or_default()
}

/// Як часто стан вікна йде в сесію (S-2.3).
const STATE_PERIOD: std::time::Duration = std::time::Duration::from_secs(2);

impl McShell {
    /// Такт стану вікна: точка повернення й позиція Code screen — у сесію,
    /// коли змінились (S-2.3).
    pub(crate) fn start_session_tick(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(STATE_PERIOD).await;
                let Ok(handle) = this.update(cx, |this, _| this.window_handle) else {
                    break;
                };
                let Some(handle) = handle else {
                    continue;
                };
                let alive = cx.update_window(handle, |_, window, cx| {
                    this.update(cx, |this, cx| this.session_tick(window, cx)).is_ok()
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn session_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.lsp_idle_tick(cx);
        let Some(host) = self.quiet() else {
            return;
        };
        let text = self.return_point().render_session();
        if self.link.return_point_unsent(&text) {
            let sent = host.set_return_point(&text);
            cx.spawn(async move |_, _| sent.await).detach();
        }
        // Позиція Code screen на екрані — щоб підхоплений відкрився там же.
        if matches!(self.screen_by_id(self.active_screen()), Some(crate::screens::Screen::File(_))) {
            self.remember_position(self.active_screen(), window, cx);
        }
    }

}

/// Заголовок списку сесій (S-4.1).
pub(crate) const SESSIONS_TITLE: &str = "Sessions";
const NEW_SESSION: &str = "<New session>";

/// Сесія табору в списку (S-2.1).
#[derive(Clone, Debug)]
pub(crate) struct SessionRow {
    pub(crate) id: u64,
    /// UUID валізи; порожній — без валізи.
    pub(crate) valise: String,
    pub(crate) name: String,
    pub(crate) machine: String,
    /// Сесію тримає вікно.
    pub(crate) held: bool,
    pub(crate) current: bool,
    pub(crate) detached_at: i64,
    pub(crate) idle_left: i64,
    pub(crate) busy_runs: u32,
    pub(crate) operations: u32,
    pub(crate) unsaved: u32,
    /// Пункти списку сесії (bigjob screen-cache EK-7.4).
    pub(crate) files: u32,
    /// Змінені буфери, що пропадуть із закриттям сесії (EK-7.5).
    pub(crate) lost: u32,
}

impl From<mc_session::SessionInfo> for SessionRow {
    fn from(s: mc_session::SessionInfo) -> Self {
        SessionRow {
            id: s.id,
            valise: s.valise,
            name: s.name,
            machine: s.machine,
            held: s.held,
            current: s.current,
            detached_at: s.detached_at,
            idle_left: s.idle_left,
            busy_runs: s.busy_runs,
            operations: s.operations,
            unsaved: s.unsaved,
            files: s.files,
            lost: s.lost,
        }
    }
}

impl SessionRow {
    /// «servers (from laptop)». Сесія з чернеток без пункту назви валізи не
    /// має (EK-5.5): назву дає каталог валіз цієї машини (`show_sessions`).
    pub(crate) fn label(&self) -> String {
        let name = match (self.valise.is_empty(), self.name.is_empty()) {
            (true, _) => "(no valise)",
            (false, true) => "(recovered)",
            (false, false) => self.name.as_str(),
        };
        if self.machine.is_empty() { name.to_string() } else { format!("{name} (from {})", self.machine) }
    }

    /// Що в сесії: «2 commands running, 1 operation, unsaved»; команди —
    /// Runs, що працюють (SPEC §37 SH-14.5).
    pub(crate) fn what(&self) -> String {
        let mut parts = Vec::new();
        let plural = |n: u32, one: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") };
        if self.busy_runs > 0 {
            parts.push(format!("{} running", plural(self.busy_runs, "command")));
        }
        if self.operations > 0 {
            parts.push(plural(self.operations, "operation"));
        }
        if self.unsaved > 0 {
            parts.push("unsaved".to_string());
        }
        parts.join(", ")
    }

    /// Рядок списку S-4.1, EK-7.4: позначка, ● — є незбережене, ▶ — щось
    /// працює, валіза, скільки файлів, коли лишилась без вікна, що працює,
    /// скільки до автозакриття.
    fn line(&self, width: usize) -> String {
        let mark = if self.current {
            '*'
        } else if self.held {
            '>'
        } else {
            ' '
        };
        let unsaved = if self.unsaved > 0 { '●' } else { ' ' };
        let running = if self.busy_runs > 0 || self.operations > 0 { '▶' } else { ' ' };
        let files = if self.files == 1 { "1 file".to_string() } else { format!("{} files", self.files) };
        let when = if self.held { "connected".to_string() } else { ago(self.detached_at) };
        let left = if self.idle_left >= 0 { format!("{} left", duration(self.idle_left)) } else { String::new() };
        let tail = format!("{files:>9}  {when:>10}  {}  {left}", self.what());
        let name_width = width.saturating_sub(mc_text::display_width(&tail) + 6).max(10);
        let name = mc_text::truncate_middle(&self.label(), name_width);
        mc_text::truncate_right(&format!("{mark}{unsaved}{running} {}  {tail}", mc_text::pad_right(&name, name_width)), width)
    }
}

/// «3h ago», «5m ago», «just now».
fn ago(at: i64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    if at <= 0 {
        return String::new();
    }
    let secs = (now - at).max(0);
    if secs < 60 { "just now".to_string() } else { format!("{} ago", duration(secs)) }
}

/// «2d», «21h», «5m».
fn duration(secs: i64) -> String {
    match secs {
        s if s >= 86_400 => format!("{}d", s / 86_400),
        s if s >= 3_600 => format!("{}h", s / 3_600),
        s => format!("{}m", (s / 60).max(1)),
    }
}

/// Сесії табору.
async fn read_sessions(camp: Rc<mc_session::CampLink>) -> Result<Vec<SessionRow>, String> {
    camp.sessions().await.map(|rows| rows.into_iter().map(SessionRow::from).collect()).map_err(|err| err.to_string())
}

/// Сесії локального табору — для діалогу валіз (S-4.3): окреме з'єднання
/// на одне питання; `None` — табору нема.
pub(crate) async fn local_camp_sessions() -> Option<Vec<SessionRow>> {
    mc_session::ask_local(async |camp| camp.sessions().await).await.map(|rows| rows.into_iter().map(SessionRow::from).collect())
}

/// Список сесій на екрані: рядки й чи це питання при відкритті валізи
/// (тоді перший рядок — `<New session>`); `local` — сесії локального
/// табору з діалогу валіз, а не табору вікна.
#[derive(Clone)]
pub(crate) struct SessionChoice {
    rows: Vec<SessionRow>,
    offer: bool,
    local: bool,
    /// Список закриває питання F8, а не людина: це не «нова сесія» (EK-7.5).
    asking: std::cell::Cell<bool>,
}

impl McShell {
    /// Нова сесія (запуск, Switch valise, Move camp, «New session»):
    /// спершу — список усіх незайнятих сесій табору, будь-якої валізи
    /// (bigjob screen-cache EK-7.1, EK-7.3). З'єднання чекає відповіді
    /// людини.
    pub(crate) fn ask_abandoned(&mut self, camp: Rc<mc_session::CampLink>, generation: u64, cx: &mut Context<Self>) {
        let sessions = read_sessions(camp.clone());
        self.link.offer(camp);
        cx.spawn(async move |this, cx| {
            let rows = sessions.await;
            this.update(cx, |this, cx| {
                // Список не прочитався — нова сесія, а причина — сповіщенням.
                let rows = rows.unwrap_or_else(|err| {
                    this.notice(format!("Cannot list the sessions of the camp: {err}"), cx);
                    Vec::new()
                });
                this.abandoned_found(generation, rows, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Незайняті сесії табору — списком, і одна теж; нема — одразу нова
    /// сесія (EK-7.1).
    fn abandoned_found(&mut self, generation: u64, rows: Vec<SessionRow>, cx: &mut Context<Self>) {
        let offering = self.link.is_offering();
        if !offering || !self.still(&crate::targets::Target::Link(generation)) {
            return;
        }
        let abandoned: Vec<SessionRow> = rows.into_iter().filter(|row| !row.held && !row.current).collect();
        if abandoned.is_empty() {
            self.open_waiting(cx);
            return;
        }
        // Список — питання людині: на старті він і відкриває вікно.
        self.with_window(move |this, window, cx| this.show_sessions(abandoned, true, false, window, cx), cx);
    }

    /// Список незайнятих сесій знову: його закрило питання F8 (EK-7.5).
    /// Закрита сесія вже закрита: `closeSession` відповідає після закриття
    /// (PT-5.5), тож список не фільтрується.
    fn offer_again(&mut self, cx: &mut Context<Self>) {
        let Some(camp) = self.link.offering_camp() else { return };
        let crate::targets::Target::Link(generation) = self.link_target() else { return };
        let sessions = read_sessions(camp.clone());
        cx.spawn(async move |this, cx| {
            let rows = sessions.await;
            this.update(cx, |this, cx| {
                let rows = rows.unwrap_or_else(|err| {
                    this.notice(format!("Cannot list the sessions of the camp: {err}"), cx);
                    Vec::new()
                });
                this.abandoned_found(generation, rows, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Нова сесія на з'єднанні, що чекало (S-4.2: «New session», Esc); його
    /// вже нема — новим з'єднанням (SC-6.2).
    pub(crate) fn open_waiting(&mut self, cx: &mut Context<Self>) {
        match self.link.take_offer() {
            Some(crate::link::Waiting::Offered(camp)) => {
                let generation = match self.link_target() {
                    crate::targets::Target::Link(generation) => generation,
                    _ => 0,
                };
                self.begin_session(camp, generation, mc_session::Take::New, cx);
            }
            Some(crate::link::Waiting::Lost) => self.connect_attach(mc_session::Take::New, cx),
            None => {}
        }
    }

    /// Підхопити сесію `id` замість нової: з'єднання, що питало, — геть.
    fn pickup_instead(&mut self, id: u64, cx: &mut Context<Self>) {
        self.link.clear();
        self.connect_attach(mc_session::Take::Pickup { id, take: false }, cx);
    }

    /// Відповідь на «Take it from that window?».
    pub(crate) fn answer_pickup_take(&mut self, yes: bool, id: u64, cx: &mut Context<Self>) {
        let how = if yes { mc_session::Take::Pickup { id, take: true } } else { mc_session::Take::New };
        self.connect_attach(how, cx);
    }

    /// Сесія вже не наша — її підхопило інше вікно (S-5.3): вікно без
    /// сесії, з Valises і Move camp.
    pub(crate) fn session_taken_over(&mut self, cx: &mut Context<Self>) {
        self.link.clear();
        let _ = self.reset_session_state(cx);
        self.modals.message("Session", "The session was taken over by another window.");
        cx.notify();
    }

    /// `SessionList` (Alt+Shift+S): сесії табору вікна (S-4.1).
    pub(crate) fn session_list(&mut self, _: &SessionList, window: &mut Window, cx: &mut Context<Self>) {
        let Some(camp) = self.link.camp() else {
            return;
        };
        let sessions = read_sessions(camp);
        let handle = window.window_handle();
        // Поточна сесія в списку — сесія цього зв'язку: після перепідключення
        // список застарів.
        let link = self.link_target();
        cx.spawn(async move |this, cx| {
            let sessions = sessions.await;
            cx.update_window(handle, |_, window, cx| {
                this.update(cx, |this, cx| match sessions {
                    Ok(rows) => {
                        if this.still(&link) {
                            this.show_sessions(rows, false, false, window, cx);
                        }
                    }
                    // Текст самої помилки: «newer host» `rpc_error` дає сам,
                    // коли методу справді нема (codeReview261008 WGF #55).
                    Err(err) => {
                        this.modals.error(format!("Cannot list the sessions\n{err}"));
                        cx.notify();
                    }
                })
                .ok();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn show_sessions(&mut self, mut rows: Vec<SessionRow>, offer: bool, local: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Поточна — першою.
        rows.sort_by_key(|row| !row.current);
        // Сесія з чернеток без пункту назви валізи не знає (EK-5.5): назва —
        // з каталогу валіз цієї машини.
        for row in rows.iter_mut().filter(|row| row.name.is_empty() && !row.valise.is_empty()) {
            if let Some(Some(name)) = self.valise_for(row) {
                row.name = name;
            }
        }
        let columns = self.window_columns(window);
        let width = (columns * 4 / 5).max(40).min(columns.saturating_sub(6));
        let mut items: Vec<String> = if offer { vec![NEW_SESSION.to_string()] } else { Vec::new() };
        // Рамка й відступи списку забирають своє.
        items.extend(rows.iter().map(|row| row.line(width.saturating_sub(4))));
        if items.is_empty() {
            items.push(String::new());
        }
        let window_rows = items.len().min(self.screen_rows(window).saturating_sub(6)).max(1);
        let choice = std::rc::Rc::new(SessionChoice { rows, offer, local, asking: std::cell::Cell::new(false) });
        let keys = choice.clone();
        self.modals.show(crate::chooser::ChooserDialog::new(SESSIONS_TITLE, items, move |this, end, window, cx| match end {
            crate::chooser::ChooserEnd::Chosen(index) => this.session_chosen((*choice).clone(), index, window, cx),
            // Список покинутих сесій при відкритті валізи: Esc — нова сесія
            // (S-4.2).
            _ if choice.offer && !choice.asking.get() => this.open_waiting(cx),
            _ => {}
        })
        .keys(crate::chooser::ChooserKeys::Rows)
        .on_key(move |this, key, index, _, cx| {
            this.session_key(key, index, &keys, cx);
        })
        .window(window_rows, width)
        .boxed());
        cx.notify();
    }

    /// Вибір у списку сесій.
    pub(crate) fn session_chosen(&mut self, choice: SessionChoice, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if choice.offer {
            match index.checked_sub(1).and_then(|i| choice.rows.get(i)).cloned() {
                Some(row) => self.offered_chosen(row, cx),
                None => self.open_waiting(cx),
            }
            return;
        }
        let Some(row) = choice.rows.get(index).cloned() else {
            return;
        };
        if row.current {
            return;
        }
        let Some(valise) = self.valise_for(&row) else {
            self.modals.message("Session", format!("The valise of this session is not in the valise list of this machine:\n{}", row.label()));
            cx.notify();
            return;
        };
        let label = row.label();
        // Підхоплення табору не міняє (S-5.4): поточний табір вікна, з
        // діалогу Valises — локальний; сесію бере той Opsbox, де вона.
        let camp = if choice.local { crate::camp::Camp::Pult } else { self.camp.clone() };
        let take = mc_session::Take::Pickup { id: row.id, take: false };
        if valise.as_deref() == self.valise_name() {
            let destination = crate::link::Destination { camp, valise: crate::link::NewValise::Same, take, pending: Default::default() };
            self.relocate_start(crate::valises::Relocation::Pickup { label, destination }, window, cx);
            return;
        }
        let Some(name) = valise else {
            let destination = crate::link::Destination { camp, valise: crate::link::NewValise::Replace(None), take, pending: Default::default() };
            self.relocate_start(crate::valises::Relocation::Pickup { label, destination }, window, cx);
            return;
        };
        // Інша валіза — спершу вона (TS-10.1).
        self.read_valise(name, move |this, opened, cx| {
            let destination = crate::link::Destination { camp, valise: crate::link::NewValise::Replace(Some(Box::new(opened))), take, pending: Default::default() };
            this.with_window(move |this, window, cx| this.relocate_start(crate::valises::Relocation::Pickup { label, destination }, window, cx), cx);
        }, |_, _| {}, cx);
    }

    /// Незайнята сесія зі списку при запуску (EK-7.2): своєї валізи —
    /// підхопити в цьому вікні; іншої — вікно відкривається з тією валізою.
    /// Валізи на цій машині нема — повідомлення, і список лишається.
    fn offered_chosen(&mut self, row: SessionRow, cx: &mut Context<Self>) {
        let own = self.valise.as_ref().map(|valise| valise.id.as_str()).unwrap_or_default();
        if row.valise == own {
            self.pickup_instead(row.id, cx);
            return;
        }
        let take = mc_session::Take::Pickup { id: row.id, take: false };
        match self.valise_for(&row) {
            None => {
                self.modals.message("Session", format!("The valise of this session is not in the valise list of this machine:\n{}", row.label()));
                cx.notify();
                self.offer_again(cx);
            }
            Some(None) => {
                let destination = crate::link::Destination { camp: self.camp.clone(), valise: crate::link::NewValise::Replace(None), take, pending: Default::default() };
                self.enter_camp(destination, crate::link::Leave::Gone, cx);
            }
            Some(Some(name)) => self.read_valise(name, move |this, opened, cx| {
                let destination = crate::link::Destination { camp: this.camp.clone(), valise: crate::link::NewValise::Replace(Some(Box::new(opened))), take, pending: Default::default() };
                this.enter_camp(destination, crate::link::Leave::Gone, cx);
            }, |this, cx| this.offer_again(cx), cx),
        }
    }

    /// Назва валізи сесії в каталозі валіз цієї машини: поточна, локальна з
    /// тим самим UUID чи запис під тією самою назвою (поінтер); `Some(None)`
    /// — сесія без валізи.
    fn valise_for(&self, row: &SessionRow) -> Option<Option<String>> {
        if row.valise.is_empty() {
            return Some(None);
        }
        if let Some(valise) = self.valise.as_ref().filter(|valise| valise.id == row.valise) {
            return Some(Some(valise.name.clone()));
        }
        let dir = mc_valise::valises_dir().fs_path().to_path_buf();
        let entries = mc_valise::list_in(&dir);
        let by_id = entries.iter().find(|entry| mc_valise::read_conf(&dir, entry).is_some_and(|conf| conf.id == row.valise));
        by_id.or_else(|| entries.iter().find(|entry| entry.name == row.name)).map(|entry| Some(entry.name.clone()))
    }

    /// F8 у списку сесій — закрити незайняту (S-4.1, EK-7.5); і в списку
    /// при запуску теж — після питання список показується знову. Незбережене,
    /// що пропаде, підтвердження називає.
    pub(crate) fn session_key(&mut self, key: &str, index: usize, choice: &SessionChoice, cx: &mut Context<Self>) -> bool {
        if !matches!(key, "f8" | "delete") {
            return false;
        }
        let row = if choice.offer { index.checked_sub(1).and_then(|i| choice.rows.get(i)) } else { choice.rows.get(index) };
        let Some(row) = row.filter(|row| !row.held && !row.current).cloned() else {
            return true;
        };
        let (local, offer) = (choice.local, choice.offer);
        choice.asking.set(true);
        self.close_chooser(cx);
        let mut text = format!("Close session \"{}\"?", row.label());
        if row.lost > 0 {
            text.push_str(&format!("\nUnsaved changes in {} will be lost.", if row.lost == 1 { "1 file".to_string() } else { format!("{} files", row.lost) }));
        }
        self.modals.show(crate::query::QueryDialog::new("Session", text, &["&Yes", "&No"], 1, true, {
            let id = row.id;
            move |this, answer, _, cx| {
                if answer == Some(0) {
                    this.close_abandoned(id, local, offer, cx);
                } else if offer {
                    this.offer_again(cx);
                }
            }
        }).boxed());
        cx.notify();
        true
    }

    /// Закрити покинуту сесію (як Close): Runs закінчуються, незбережене — у
    /// чернетках. Відповідь — після закриття (PT-5.5): сесію тримає вікно —
    /// людині; `offer` — далі список знову.
    pub(crate) fn close_abandoned(&mut self, id: u64, local: bool, offer: bool, cx: &mut Context<Self>) {
        let closing: futures::future::LocalBoxFuture<'static, Result<mc_session::SessionClosed, String>> = if local {
            // Сесія локального табору з діалогу валіз — окремим з'єднанням.
            Box::pin(async move { mc_session::ask_local(async |camp| camp.close_session(id).await).await.ok_or_else(|| "the host process does not answer".to_string()) })
        } else {
            let Some(camp) = self.link.camp() else {
                return;
            };
            Box::pin(async move { camp.close_session(id).await.map_err(|err| err.to_string()) })
        };
        cx.spawn(async move |this, cx| {
            let closed = closing.await;
            this.update(cx, |this, cx| {
                match closed {
                    Ok(mc_session::SessionClosed::Closed | mc_session::SessionClosed::Gone) => {}
                    Ok(mc_session::SessionClosed::Held { machine }) => {
                        let on = if machine.is_empty() { String::new() } else { format!(" (on {machine})") };
                        this.modals.message("Session", format!("The session is not closed: it is open in another window{on}."));
                    }
                    Err(err) => this.notice(format!("Cannot close the session: {err}"), cx),
                }
                if offer {
                    this.offer_again(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
