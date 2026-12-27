//! Власник модального шару вікна (SPEC §36.1, DR-151).
//!
//! Модалки лежать стеком: видно лише верхню, і лише вона бере клавіші й
//! мишу. Кожна модалка — діалог-об'єкт (EN-12). Показ повертає квиток;
//! зняти модалку може лише каркас діалогів: сам діалог своєю відповіддю чи
//! `McShell::dismiss` за квитком, що кличе продовження скасування. Фонова
//! відповідь, якій треба щось показати, кладе своє поверх — чужого вона не
//! чіпає. Результати Find на час перегляду файла відкладаються (`shelve`) і
//! повертаються, коли закривається саме той екран.
//!
//! Діалоги лежать на тому боці вікна, де їх показано, — Code чи Shell layer
//! (SPEC O-1.7, DR-549). Людина переходить на інший бік — стек лишається
//! чекати її на своєму (`park`), а вертається, коли той бік знову на екрані
//! (`unpark`).
//!
//! Діалог належить світу — сесії, в якій його показано (SPEC transitions
//! TS-2): зміна сесії знімає діалоги старого світу, і продовження не
//! виконується в чужій сесії. Діалоги вікна (повідомлення, з'єднання,
//! валізи) світу не мають і переживають зміну сесії.

use crate::dialog::Dialog;

/// Квиток на показану модалку: без нього її не зняти і не підмінити.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Ticket(u64);

impl Ticket {
    /// Квиток як адресат кліків `mc_widget`.
    pub(crate) fn tag(self) -> u64 {
        self.0
    }

    pub(crate) fn from_tag(tag: u64) -> Self {
        Self(tag)
    }
}

/// Місце діалогу в стеку; `None` — діалог позичений на виклик.
struct Entry {
    ticket: Ticket,
    dialog: Option<Box<dyn Dialog>>,
    /// Світ, у якому показано; `None` — діалог вікна.
    world: Option<u64>,
    /// Фокус і курсор груп бази діалогу (DB-1.3).
    base: crate::dialog_base::BaseState,
}

/// Бік вікна, на якому лежить діалог (O-1.7).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Side {
    Code,
    Shell,
}

struct Shelved {
    entry: Entry,
    /// Екран, на закриття якого модалка повертається на стек.
    screen: u64,
}

#[derive(Default)]
pub(crate) struct Modals {
    /// Останній — верхній.
    stack: Vec<Entry>,
    shelved: Vec<Shelved>,
    /// Діалоги боку, з якого людина пішла, — знизу вгору, як на стеку.
    parked: Vec<(Side, Entry)>,
    next: u64,
    /// Номер світу (сесії вікна): його збільшує зміна сесії.
    world: u64,
}

impl Modals {
    fn ticket(&mut self) -> Ticket {
        self.next += 1;
        Ticket(self.next)
    }

    fn entry(&self, ticket: Ticket) -> Option<&Entry> {
        self.stack.iter().chain(self.parked.iter().map(|(_, entry)| entry)).find(|entry| entry.ticket == ticket)
    }

    fn entry_mut(&mut self, ticket: Ticket) -> Option<&mut Entry> {
        self.stack.iter_mut().chain(self.parked.iter_mut().map(|(_, entry)| entry)).find(|entry| entry.ticket == ticket)
    }

    /// Показує діалог поверх усього; те, що було, лишається під ним.
    /// Діалог належить поточному світу.
    pub(crate) fn show(&mut self, dialog: Box<dyn Dialog>) -> Ticket {
        let world = Some(self.world);
        self.push(dialog, world)
    }

    /// Діалог поточного світу під усіма відкритими: вікно операції, яку
    /// підхоплено чи запущено під діалогами, — діалоги лишаються над ним
    /// (SPEC transitions TS-14).
    pub(crate) fn show_beneath(&mut self, dialog: Box<dyn Dialog>) -> Ticket {
        crate::moves::event(format!("dialog {} opened beneath", dialog.journal_name()));
        let ticket = self.ticket();
        let base = crate::dialog::initial_base(&*dialog);
        self.stack.insert(0, Entry { ticket, dialog: Some(dialog), world: Some(self.world), base });
        ticket
    }

    /// Діалог вікна: зміна сесії його не знімає (з'єднання, валізи,
    /// повідомлення без продовження).
    pub(crate) fn show_window(&mut self, dialog: Box<dyn Dialog>) -> Ticket {
        self.push(dialog, None)
    }

    fn push(&mut self, dialog: Box<dyn Dialog>, world: Option<u64>) -> Ticket {
        crate::moves::event(format!("dialog {} opened", dialog.journal_name()));
        let ticket = self.ticket();
        let base = crate::dialog::initial_base(&*dialog);
        self.stack.push(Entry { ticket, dialog: Some(dialog), world, base });
        ticket
    }

    pub(crate) fn message(&mut self, title: impl Into<String>, body: impl Into<String>) -> Ticket {
        self.show_window(crate::messages::message(title, body))
    }

    /// Червоне повідомлення про помилку: єдине місце із заголовком «Error».
    pub(crate) fn error(&mut self, body: impl Into<String>) -> Ticket {
        self.show_window(crate::messages::error(body))
    }

    pub(crate) fn warning(&mut self, body: impl Into<String>) -> Ticket {
        self.show_window(crate::messages::warning(body))
    }

    /// Поточний світ.
    pub(crate) fn world(&self) -> u64 {
        self.world
    }

    /// Сесію змінено: новий світ. Повертає квитки діалогів старого — у
    /// стеку, на іншому боці й відкладених; знімає їх той, хто кличе продовження
    /// (`McShell::dismiss`).
    pub(crate) fn next_world(&mut self) -> Vec<Ticket> {
        self.world += 1;
        let world = self.world;
        let old = |entry: &Entry| entry.world.is_some_and(|shown| shown != world);
        let parked = self.parked.iter().map(|(_, entry)| entry);
        self.stack.iter().chain(parked).filter(|entry| old(entry)).chain(self.shelved.iter().map(|shelved| &shelved.entry).filter(|entry| old(entry))).map(|entry| entry.ticket).collect()
    }

    /// Заглушка очікування (O-1.4): тримає клавіші, поки дія чекає;
    /// `notice` — її очікування на обліку вікна, видне блоком;
    /// `cancelled` — прапорець задачі з файлами, який ставить Esc.
    pub(crate) fn wait(&mut self, notice: Option<crate::waits::WaitGuard>, cancelled: Option<std::rc::Rc<crate::call::FsTaskEnd>>) -> Ticket {
        self.show(Box::new(crate::messages::WaitDialog { cancelled, on_cancel: None, _notice: notice, work: None }))
    }

    /// Заглушка очікування, яку Esc знімає з дією `on_cancel` (SPEC
    /// first-stage-edit FS-3.5): скасування — справжнє, а не лише зникнення
    /// блоку.
    pub(crate) fn wait_cancel(&mut self, notice: crate::waits::WaitGuard, on_cancel: crate::messages::OnCancel) -> Ticket {
        self.show(Box::new(crate::messages::WaitDialog { cancelled: None, on_cancel: Some(on_cancel), _notice: Some(notice), work: None }))
    }

    /// Заглушка вікна (`wait_for`, SO-1.8): Esc — `on_cancel`. Зміна сесії
    /// її не знімає: з'єднання й валіза — справа вікна (TS-2.2).
    pub(crate) fn wait_window(&mut self, notice: crate::waits::WaitGuard, on_cancel: crate::messages::OnCancel) -> Ticket {
        self.show_window(Box::new(crate::messages::WaitDialog { cancelled: None, on_cancel: Some(on_cancel), _notice: Some(notice), work: None }))
    }

    /// Заглушка `ticket` бере роботу у володіння; заглушки вже нема — робота
    /// нікому не потрібна й кидається.
    pub(crate) fn hold_work(&mut self, ticket: Ticket, work: gpui::Task<()>) {
        let mut work = Some(work);
        self.with::<crate::messages::WaitDialog, _>(ticket, |wait| wait.work = work.take());
        drop(work);
    }

    /// Робота дочекалась відповіді: заглушка її відпускає, щоб зняття
    /// заглушки не скасувало задачу, яка саме доходить до кінця.
    pub(crate) fn release_work(&mut self, ticket: Ticket) {
        if let Some(Some(work)) = self.with::<crate::messages::WaitDialog, _>(ticket, |wait| wait.work.take()) {
            work.detach();
        }
    }

    /// Підмінює діалог з цим квитком, лишаючи квиток і місце в стеку.
    /// `false` — його вже нема.
    pub(crate) fn replace(&mut self, ticket: Ticket, dialog: Box<dyn Dialog>) -> bool {
        match self.entry_mut(ticket) {
            Some(entry) => {
                entry.base = crate::dialog::initial_base(&*dialog);
                entry.dialog = Some(dialog);
                true
            }
            None => false,
        }
    }

    /// Знімає діалог без продовження — лише для каркаса діалогів
    /// (`dismiss`, `with_dialog`).
    pub(crate) fn remove(&mut self, ticket: Ticket) -> Option<Box<dyn Dialog>> {
        if let Some(index) = self.stack.iter().position(|entry| entry.ticket == ticket) {
            return self.stack.remove(index).dialog;
        }
        if let Some(index) = self.parked.iter().position(|(_, entry)| entry.ticket == ticket) {
            return self.parked.remove(index).1.dialog;
        }
        // Відкладений (результати Find на час перегляду файла).
        let index = self.shelved.iter().position(|shelved| shelved.entry.ticket == ticket)?;
        self.shelved.remove(index).entry.dialog
    }

    /// Позичає діалог `ticket` на виклик: місце в стеку лишається за ним
    /// (`restore` кладе його туди ж), а діалог, показаний під час виклику,
    /// лягає над ним, а не під нього.
    pub(crate) fn borrow(&mut self, ticket: Ticket) -> Option<Box<dyn Dialog>> {
        self.entry_mut(ticket)?.dialog.take()
    }

    pub(crate) fn restore(&mut self, ticket: Ticket, dialog: Box<dyn Dialog>) {
        if let Some(entry) = self.entry_mut(ticket) {
            entry.dialog = Some(dialog);
        }
    }

    /// Стан бази діалогу `ticket`: фокус і курсор груп.
    pub(crate) fn base(&self, ticket: Ticket) -> Option<&crate::dialog_base::BaseState> {
        self.entry(ticket).map(|entry| &entry.base)
    }

    pub(crate) fn set_base(&mut self, ticket: Ticket, base: crate::dialog_base::BaseState) {
        if let Some(entry) = self.entry_mut(ticket) {
            entry.base = base;
        }
    }

    /// Поле у фокусі діалогу `ticket` (вставка, голос, `zmc-cmd`, Alt-h).
    pub(crate) fn current_field(&mut self, ticket: Ticket) -> Option<&mut crate::Input> {
        let entry = self.entry_mut(ticket)?;
        let focus = entry.base.focus;
        crate::dialog::current_field(&mut **entry.dialog.as_mut()?, focus)
    }

    /// Фокус верхнього діалогу — на полі вводу (оверлей, SPEC key-place
    /// KP-2.6).
    pub(crate) fn top_field_focused(&self) -> bool {
        let Some(entry) = self.stack.last() else { return false };
        let Some(dialog) = entry.dialog.as_deref() else { return false };
        let widgets = dialog.widgets();
        let focus = crate::dialog_base::settle(&widgets, entry.base.focus, dialog.initial_focus());
        focus.and_then(|id| crate::dialog_base::find(&widgets, id)).is_some_and(|widget| widget.kind == crate::dialog_base::WidgetKind::Field)
    }

    /// Діалог за квитком — для малювання.
    pub(crate) fn dialog(&self, ticket: Ticket) -> Option<&dyn Dialog> {
        self.entry(ticket)?.dialog.as_deref()
    }

    /// Верхній діалог, якщо він не позичений.
    pub(crate) fn top_dialog(&self) -> Option<&dyn Dialog> {
        self.stack.last()?.dialog.as_deref()
    }

    /// Виклик над діалогом виду `T` за квитком, де б у стеку він не був, —
    /// хоч і серед відкладених.
    pub(crate) fn with<T: 'static, R>(&mut self, ticket: Ticket, call: impl FnOnce(&mut T) -> R) -> Option<R> {
        let shelved = self.shelved.iter_mut().map(|shelved| &mut shelved.entry);
        let parked = self.parked.iter_mut().map(|(_, entry)| entry);
        let entry = self.stack.iter_mut().chain(parked).chain(shelved).find(|entry| entry.ticket == ticket)?;
        entry.dialog.as_mut()?.as_any_mut().downcast_mut::<T>().map(call)
    }

    /// У стеку є діалог, що чекає людини, — не лише заглушки очікування:
    /// вікну на старті пора на екран (`McShell::wants_window`).
    pub(crate) fn asks(&self) -> bool {
        self.stack.iter().any(|entry| entry.dialog.as_ref().is_some_and(|dialog| !dialog.as_any().is::<crate::messages::WaitDialog>()))
    }

    /// Верхній — діалог виду `T`.
    pub(crate) fn top_is<T: 'static>(&self) -> bool {
        self.top_as::<T>().is_some()
    }

    /// Верхній діалог виду `T`.
    pub(crate) fn top_as<T: 'static>(&self) -> Option<&T> {
        self.top_dialog()?.as_any().downcast_ref::<T>()
    }

    pub(crate) fn top_ticket(&self) -> Option<Ticket> {
        self.stack.last().map(|entry| entry.ticket)
    }

    /// Квиток діалогу під верхнім — того, що видно з-під верхнього
    /// (`Layer::Under`).
    pub(crate) fn under_ticket(&self) -> Option<Ticket> {
        let len = self.stack.len();
        (len >= 2).then(|| self.stack[len - 2].ticket)
    }

    pub(crate) fn is_open(&self, ticket: Ticket) -> bool {
        self.entry(ticket).is_some()
    }

    /// Сирий стан: назовні шару вводу його не видно — там питають
    /// `can_show_modal` чи `input_layer` (R-51).
    pub(super) fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    /// Людина йде з боку `side`: його діалоги чекають її там (O-1.7).
    pub(crate) fn park(&mut self, side: Side) {
        for entry in &self.stack {
            crate::moves::event(format!("dialog {} left on {side:?}", entry.dialog.as_ref().map_or("?", |dialog| dialog.journal_name())));
        }
        self.parked.extend(self.stack.drain(..).map(|entry| (side, entry)));
    }

    /// На боці `side` чекають діалоги.
    pub(crate) fn waits_on(&self, side: Side) -> bool {
        self.parked.iter().any(|(parked, _)| *parked == side)
    }

    /// Бік `side` знову на екрані: його діалоги — на стек, під тим, що там уже
    /// є (показане, поки людини там не було). `true` — було що вертати.
    pub(crate) fn unpark(&mut self, side: Side) -> bool {
        let (back, stay): (Vec<_>, Vec<_>) = std::mem::take(&mut self.parked).into_iter().partition(|(parked, _)| *parked == side);
        self.parked = stay;
        let returned = !back.is_empty();
        self.stack.splice(0..0, back.into_iter().map(|(_, entry)| entry));
        returned
    }

    /// Знімає модалку зі стеку й відкладає до закриття екрана `screen`.
    pub(crate) fn shelve(&mut self, ticket: Ticket, screen: u64) -> bool {
        let Some(index) = self.stack.iter().position(|entry| entry.ticket == ticket) else {
            return false;
        };
        let entry = self.stack.remove(index);
        self.shelved.push(Shelved { entry, screen });
        true
    }

    /// Повертає на верх стеку все, що відкладено для екрана `screen`.
    pub(crate) fn unshelve(&mut self, screen: u64) -> bool {
        let mut returned = false;
        let mut index = 0;
        while index < self.shelved.len() {
            if self.shelved[index].screen == screen {
                let shelved = self.shelved.remove(index);
                self.stack.push(shelved.entry);
                returned = true;
            } else {
                index += 1;
            }
        }
        returned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(text: &str) -> Box<dyn Dialog> {
        crate::messages::message("T", text)
    }

    fn body(m: &Modals, ticket: Option<Ticket>) -> &str {
        ticket
            .and_then(|ticket| m.dialog(ticket))
            .and_then(|dialog| dialog.as_any().downcast_ref::<crate::messages::MessageDialog>())
            .map_or("", |message| message.body.as_str())
    }

    #[test]
    fn show_leaves_under_intact() {
        let mut m = Modals::default();
        let a = m.show(msg("a"));
        let b = m.show(msg("b"));
        assert_eq!(body(&m, m.top_ticket()), "b");
        assert_eq!(body(&m, m.under_ticket()), "a");
        assert!(m.remove(a).is_some());
        assert_eq!(body(&m, m.top_ticket()), "b");
        assert!(m.is_open(b) && !m.is_open(a));
        assert!(m.remove(a).is_none());
    }

    /// SPEC transitions TS-2: зміна сесії знімає діалоги старого світу — у
    /// стеку й відкладені (R-29), — а діалоги вікна й повідомлення лишає.
    /// Заглушка `run_fs` належить світу: після зміни її вже нема, і
    /// `fs_wait_end` не кличе продовження.
    #[test]
    fn новий_світ_знімає_діалоги_старого() {
        let mut m = Modals::default();
        let copy = m.show(msg("Copy"));
        let wait = m.wait(None, None);
        let shelved = m.show(msg("Find"));
        assert!(m.shelve(shelved, 7));
        let lost = m.show_window(msg("The session is lost"));
        let note = m.message("Session", "taken over");
        let old = m.next_world();
        assert_eq!(old, [copy, wait, shelved]);
        for ticket in old {
            assert!(m.remove(ticket).is_some(), "знімається і відкладений");
        }
        assert!(m.is_open(lost) && m.is_open(note));
        assert!(!m.unshelve(7), "відкладене старого світу не повертається");
        // Новий світ: показане після зміни — його, наступна зміна знімає.
        let fresh = m.show(msg("Copy"));
        assert_eq!(m.next_world(), [fresh]);
    }

    #[test]
    fn replace_keeps_ticket_and_place() {
        let mut m = Modals::default();
        let a = m.show(msg("a"));
        m.show(msg("b"));
        assert!(m.replace(a, msg("a2")));
        assert_eq!(body(&m, m.under_ticket()), "a2");
        assert!(m.is_open(a));
        m.remove(a);
        assert!(!m.replace(a, msg("a3")));
    }

    #[test]
    fn shelve_returns_in_order() {
        let mut m = Modals::default();
        let a = m.show(msg("a"));
        let b = m.show(msg("b"));
        assert!(m.shelve(a, 7));
        assert!(m.shelve(b, 7));
        assert!(m.is_empty());
        assert!(!m.unshelve(8));
        assert!(m.unshelve(7));
        assert_eq!(body(&m, m.top_ticket()), "b");
        assert_eq!(body(&m, m.under_ticket()), "a");
    }

    /// SPEC O-1.7: діалоги боку, з якого людина пішла, лишаються там, живі для
    /// своїх квитків, а повертаються під показане без людини.
    #[test]
    fn діалоги_чекають_на_своєму_боці() {
        let mut m = Modals::default();
        let project = m.show(msg("Project"));
        let clone = m.show(msg("Clone"));
        m.park(Side::Code);
        assert!(m.is_empty() && m.top_ticket().is_none());
        assert!(m.waits_on(Side::Code) && !m.waits_on(Side::Shell));
        assert!(m.is_open(clone), "фонова відповідь знаходить свій діалог");
        assert!(m.replace(clone, msg("Clone 2")));
        let password = m.show(msg("Password"));
        assert!(!m.unpark(Side::Shell));
        assert!(m.unpark(Side::Code) && !m.waits_on(Side::Code));
        assert_eq!(m.top_ticket(), Some(password));
        assert!(m.remove(password).is_some());
        assert_eq!(body(&m, m.top_ticket()), "Clone 2");
        assert_eq!(m.under_ticket(), Some(project));
        // Зміна сесії й зняття за квитком дістають і діалог на іншому боці.
        m.park(Side::Code);
        assert_eq!(m.next_world(), [project, clone]);
        assert!(m.remove(project).is_some() && !m.is_open(project));
    }

    #[test]
    fn borrow_keeps_place() {
        let mut m = Modals::default();
        let a = m.show(msg("a"));
        let dialog = m.borrow(a).unwrap();
        let b = m.show(msg("b"));
        assert!(m.top_dialog().is_some() && m.dialog(a).is_none());
        m.restore(a, dialog);
        assert_eq!(m.top_ticket(), Some(b));
        assert_eq!(body(&m, m.under_ticket()), "a");
    }
}
