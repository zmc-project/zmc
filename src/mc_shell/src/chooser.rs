//! Список рядків із вибором (bigjob entities EN-12): історії (F-2.10),
//! списки-вікна (`listbox_window_new`), доповнення, меню, екрани. Рядки —
//! лише підписи; що вибрано, знає продовження, яке задав той, хто показав
//! список, разом зі знімком даних, які людина бачила.

use std::rc::Rc;

use super::*;
use crate::dialog::{Dialog, DialogCx, DialogEnd, DialogKey, DialogView, Place, RenderCx, dialog_any};
use crate::modal::ListPlace;

/// Як скінчився список.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ChooserEnd {
    /// Рядок вибрано (Enter, подвійний клік, гаряча клавіша).
    Chosen(usize),
    /// Команда, що закриває список дією над рядком (View і Edit історії
    /// файлів).
    Row(RowCommand, usize),
    /// Esc чи зняття ззовні.
    Cancelled,
}

/// Команда над рядком списку. Клавіші дає keymap, розділ списку, — не код:
/// інакше їх не перепризначити, і шпаргалка про них не знає (DB-2.1a).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RowCommand {
    View,
    Edit,
    Search,
    Delete,
    Clear,
    RemoveScreenshots,
}

impl RowCommand {
    fn of(action: &dyn gpui::Action) -> Option<Self> {
        let any = action.as_any();
        [
            (any.is::<View>(), Self::View),
            (any.is::<Edit>(), Self::Edit),
            (any.is::<Search>(), Self::Search),
            (any.is::<Delete>(), Self::Delete),
            (any.is::<Clear>(), Self::Clear),
            (any.is::<RemoveScreenshots>(), Self::RemoveScreenshots),
        ]
        .into_iter()
        .find_map(|(is, command)| is.then_some(command))
    }
}

/// Власні клавіші списку.
pub(crate) enum ChooserKeys {
    Plain,
    /// «Choose syntax highlighting»: `a` — `< Auto >`, `r` — `< Reload
    /// Current Syntax >` (гарячі клавіші `edit_syntax_dialog`).
    Syntax,
    /// «Choose codepage»: `-` — без перекодування, далі гарячі клавіші
    /// сторінок (`listbox_check_hotkey`).
    Codepage,
    /// «User menu»: перша літера рядка — пункт (`listbox_check_hotkey`,
    /// точний збіг); пункт без гарячої літери починається з пробілу.
    Hotkeys,
    /// Історія файлів, розділ `[filehistory]`: `Delete` — запис геть, `Clear` —
    /// усі, з питанням (`listbox.c:306`); `View` і `Edit` — відкрити.
    FileHistory,
    /// Команди рядка — обробнику списку; список лишається, обробник сам
    /// вирішує, закривати його чи ні. Ім'я — розділ keymap цього списку:
    /// свій у кожного, щоб шпаргалка не показувала того, чого список не вміє.
    Rows(&'static str),
    /// Доповнення Prompt (`query_callback`, `input_complete.c`): знак і
    /// Backspace ідуть у Prompt і звужують список до варіантів, що
    /// починаються з набраного слова; порожній список закривається. Інша
    /// клавіша правки закриває список і діє в Prompt.
    Completion(CompletionFilter),
}

/// Слово, яке доповнює список, і всі варіанти bash.
pub(crate) struct CompletionFilter {
    /// Слово в Prompt без екранування: від початку слова до курсора.
    pub word: String,
    /// Довжина слова в знаках, коли список з'явився: Backspace далі — уже
    /// не звуження, а правка, що закриває список.
    pub base: usize,
    pub all: Vec<String>,
    /// Номери у `all` рядків, які список показує зараз.
    pub shown: Vec<usize>,
}

impl CompletionFilter {
    /// Номери у `all` варіантів, що починаються з набраного слова.
    fn matching(&self) -> Vec<usize> {
        (0..self.all.len()).filter(|&i| self.all[i].starts_with(&self.word)).collect()
    }
}

type Then = Box<dyn FnOnce(&mut McShell, ChooserEnd, &mut Window, &mut Context<McShell>)>;

/// Команда рядка списку: команда, номер рядка й квиток самого списку — дія
/// над рядком знімає свій список за квитком (`dismiss`), а не верхній, який
/// у мить відповіді може бути вже чужим (O-2.2, R-109).
type OnKey = Rc<dyn Fn(&mut McShell, RowCommand, usize, crate::modals::Ticket, &mut Window, &mut Context<McShell>)>;

pub(crate) struct ChooserDialog {
    pub title: String,
    pub items: Vec<String>,
    /// Номер рядка в тому списку, з яким діалог відкрили: Delete в історії
    /// файлів прибирає рядок, а продовження знає рядки за первісним
    /// знімком (R-261).
    origin: Vec<usize>,
    pub selected: usize,
    /// Перший видимий рядок (`WListbox.top`).
    pub top: usize,
    /// Список історії (`history_show`): компактний діалог на обчисленому
    /// місці; `caption` — його напис («History», доповнення — без нього).
    pub place: Option<(ListPlace, &'static str)>,
    /// Список-вікно (`listbox_window_new`): рядків і ширина списку.
    pub window: Option<(usize, usize)>,
    pub keys: ChooserKeys,
    on_key: Option<OnKey>,
    end: ChooserEnd,
    then: Option<Then>,
}

impl ChooserDialog {
    pub(crate) fn new(title: impl Into<String>, items: Vec<String>, then: impl FnOnce(&mut McShell, ChooserEnd, &mut Window, &mut Context<McShell>) + 'static) -> Self {
        Self {
            title: title.into(),
            origin: (0..items.len()).collect(),
            items,
            selected: 0,
            top: 0,
            place: None,
            window: None,
            keys: ChooserKeys::Plain,
            on_key: None,
            end: ChooserEnd::Cancelled,
            then: Some(Box::new(then)),
        }
    }

    /// Вибраний рядок на початку.
    pub(crate) fn selected(mut self, selected: usize) -> Self {
        self.selected = selected;
        self.top = self.top.max(selected.saturating_sub(self.lines().saturating_sub(1)));
        self
    }

    pub(crate) fn window(mut self, rows: usize, cols: usize) -> Self {
        self.window = Some((rows, cols));
        self.top = self.selected.saturating_sub(rows.saturating_sub(1));
        self
    }

    pub(crate) fn placed(mut self, place: ListPlace, caption: &'static str, top: usize) -> Self {
        self.place = Some((place, caption));
        self.top = top;
        self
    }

    pub(crate) fn keys(mut self, keys: ChooserKeys) -> Self {
        self.keys = keys;
        self
    }

    /// Команди рядка (`ChooserKeys::Rows`) — обробнику.
    pub(crate) fn on_key(mut self, on_key: impl Fn(&mut McShell, RowCommand, usize, crate::modals::Ticket, &mut Window, &mut Context<McShell>) + 'static) -> Self {
        self.on_key = Some(Rc::new(on_key));
        self
    }

    pub(crate) fn boxed(self) -> Box<dyn crate::dialog::Dialog> {
        Box::new(self)
    }

    /// Видимих рядків; `None` — список по центру без прокрутки.
    fn lines(&self) -> usize {
        self.place.map(|(place, _)| place.lines()).or(self.window.map(|(rows, _)| rows)).unwrap_or(1).max(1)
    }

    /// Вибраний — завжди видимий (`listbox_select_entry`).
    fn set_selected(&mut self, selected: usize) {
        self.selected = selected;
        let lines = self.lines();
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + lines {
            self.top = self.selected + 1 - lines;
        }
    }

    fn step(&mut self, delta: isize) {
        let count = self.items.len().max(1) as isize;
        self.set_selected((self.selected as isize + delta).rem_euclid(count) as usize);
    }

    fn choose(&mut self, index: usize) -> DialogKey {
        if index >= self.items.len() {
            return DialogKey::Taken;
        }
        self.selected = index;
        self.end = ChooserEnd::Chosen(index);
        DialogKey::Done
    }

    fn row_command(&mut self, command: RowCommand, cx: &mut DialogCx) -> DialogKey {
        match (&self.keys, command) {
            (ChooserKeys::Rows(_), _) => {
                let Some(on_key) = self.on_key.clone() else { return DialogKey::Pass };
                let (index, ticket) = (self.selected, cx.ticket);
                cx.after(move |shell, window, cx| on_key(shell, command, index, ticket, window, cx));
                DialogKey::Taken
            }
            (ChooserKeys::FileHistory, RowCommand::Clear) => {
                // Питання — поверх списку: він лишається під ним.
                let (ticket, items) = (cx.ticket, self.items.clone());
                cx.after(move |shell, _, cx| shell.file_history_clear_ask(ticket, items, cx));
                DialogKey::Taken
            }
            (ChooserKeys::FileHistory, _) if self.items.is_empty() => DialogKey::Taken,
            (ChooserKeys::FileHistory, RowCommand::Delete) => {
                let gone = self.items.remove(self.selected);
                if self.selected < self.origin.len() {
                    self.origin.remove(self.selected);
                }
                self.selected = self.selected.min(self.items.len().saturating_sub(1));
                self.top = self.top.min(self.selected);
                cx.after(move |shell, _, cx| shell.file_history_forget(gone, cx));
                // Список спорожнів від руки людини — закривається.
                if self.items.is_empty() { DialogKey::Cancelled } else { DialogKey::Taken }
            }
            (ChooserKeys::FileHistory, RowCommand::View | RowCommand::Edit) => {
                self.end = ChooserEnd::Row(command, self.selected);
                DialogKey::Done
            }
            _ => DialogKey::Pass,
        }
    }
}

impl Dialog for ChooserDialog {
    fn context(&self) -> &'static str {
        match self.keys {
            ChooserKeys::FileHistory => "filehistory",
            ChooserKeys::Rows(section) => section,
            _ => "chooser",
        }
    }

    fn types_into_prompt(&self) -> bool {
        matches!(self.keys, ChooserKeys::Completion(_))
    }

    /// Один віджет — список: стрілки, набір і літери — його (DB-2.3).
    fn widgets(&self) -> Vec<crate::dialog_base::Widget> {
        vec![crate::dialog_base::Widget::list(0)]
    }

    fn key(&mut self, key: &gpui::Keystroke, cx: &mut DialogCx) -> DialogKey {
        let m = &key.modifiers;
        let name = key.key.as_str();
        let none = *m == gpui::Modifiers::none();
        // Up/Down — рядок по колу, як `listbox` MC.
        if none && matches!(name, "up" | "down") {
            self.step(if name == "up" { -1 } else { 1 });
            return DialogKey::Taken;
        }
        // PgUp/PgDn — на сторінку без рядка, Home/End — до краю.
        if none {
            let lines = self.lines();
            let last = self.items.len().saturating_sub(1);
            let target = match name {
                "pageup" => Some(self.selected.saturating_sub(lines - 1)),
                "pagedown" => Some((self.selected + lines - 1).min(last)),
                "home" => Some(0),
                "end" => Some(last),
                _ => None,
            };
            if let Some(target) = target {
                self.set_selected(target);
                return DialogKey::Taken;
            }
        }
        if let ChooserKeys::Completion(filter) = &mut self.keys {
            let printable = !m.control && !m.alt && !m.platform && key.key_char.as_deref().is_some_and(|c| c.chars().count() == 1 && !c.chars().any(char::is_control));
            let forward = key.clone();
            let narrow = if printable {
                filter.word.push_str(key.key_char.as_deref().unwrap_or_default());
                true
            } else if none && name == "backspace" && filter.word.chars().count() > filter.base {
                filter.word.pop();
                true
            } else if m.control || m.alt || matches!(name, "backspace" | "delete" | "left" | "right") {
                false
            } else {
                return DialogKey::Pass;
            };
            cx.after(move |shell, _, cx| {
                shell.prompt.typed_key(&forward);
                cx.notify();
            });
            if !narrow {
                return DialogKey::Cancelled;
            }
            let shown = filter.matching();
            if shown.is_empty() {
                return DialogKey::Cancelled;
            }
            self.items = shown.iter().map(|&i| filter.all[i].clone()).collect();
            filter.shown = shown;
            self.selected = 0;
            self.top = 0;
            return DialogKey::Taken;
        }
        match self.keys {
            ChooserKeys::Syntax if none => match name {
                "a" => self.choose(0),
                "r" => self.choose(1),
                _ => DialogKey::Pass,
            },
            ChooserKeys::Codepage => {
                let Some(c) = name.chars().next().filter(|_| name.chars().count() == 1) else { return DialogKey::Pass };
                let index = if c == '-' { Some(0) } else { (0..self.items.len().saturating_sub(1)).find(|&i| crate::screens::codepage_hotkey(i) == c).map(|i| i + 1) };
                index.map_or(DialogKey::Pass, |index| self.choose(index))
            }
            ChooserKeys::Hotkeys if !m.control && !m.alt => {
                let Some(c) = key.key_char.as_deref().and_then(|k| k.chars().next()).filter(|c| !c.is_whitespace()) else { return DialogKey::Pass };
                self.items.iter().position(|item| item.starts_with(c)).map_or(DialogKey::Pass, |index| self.choose(index))
            }
            _ => DialogKey::Pass,
        }
    }

    fn action(&mut self, action: &dyn gpui::Action, cx: &mut DialogCx) -> DialogKey {
        if let Some(command) = RowCommand::of(action) {
            return self.row_command(command, cx);
        }
        if action.as_any().is::<DialogOk>() {
            if self.items.get(self.selected).is_none() {
                return DialogKey::Cancelled;
            }
            return self.choose(self.selected);
        }
        DialogKey::Pass
    }

    fn click_row(&mut self, index: usize, clicks: usize, _: &mut DialogCx) -> DialogKey {
        if index >= self.items.len() {
            return DialogKey::Taken;
        }
        self.set_selected(index);
        if clicks >= 2 { self.choose(index) } else { DialogKey::Taken }
    }

    /// Колесо — рядок угору чи вниз, як стрілка, але без переходу з кінця на
    /// початок (`listbox_back (l, FALSE)`).
    fn wheel(&mut self, _: usize, up: bool, _: &mut DialogCx) -> DialogKey {
        if up && self.selected > 0 {
            self.set_selected(self.selected - 1);
        } else if !up && self.selected + 1 < self.items.len() {
            self.set_selected(self.selected + 1);
        }
        DialogKey::Taken
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let shell = rcx.shell;
        let m = rcx.metrics();
        let t = &shell.theme;
        // Список-вікно (`listbox_window_new`): звичайний діалог у кольорах
        // popup-меню, список з колонки 2, по центру з `WPOS_TRYUP`.
        if let Some((rows, cols)) = self.window {
            let width = cols.saturating_sub(2);
            let list = mc_widget::listbox_rows(&self.items, self.top, self.selected, rows, width + 2, t.popup, t.popup_selected, m);
            // Смуга прокрутки — на правій рамці, як у списку на місці
            // (`listbox_draw_scrollbar`, R-205): рамка — за колонку правіше
            // від кінця списку.
            let marks = mc_widget::listbox_scroll_marks(self.items.len(), self.top, self.selected, rows);
            let mut framed_list = div().relative().ml(-m.cell_width).child(list);
            for (row, mark) in marks.iter().enumerate() {
                if let Some(mark) = mark {
                    framed_list = framed_list.child(div().absolute().left(m.width_of(width + 2)).top(m.line_height * row as f32).bg(t.popup_frame.bg).child(rcx.text(mark.to_string(), t.popup_frame, Some(1))));
                }
            }
            let body = rcx.wheel(framed_list, 0);
            let dialog = crate::modal::dialog_frame(&self.title, width, t.popup_frame, t.popup_title, t.shadow, m, body);
            let height = rows + 4;
            let mut y = rcx.rows.saturating_sub(height) / 2;
            if y > 3 {
                y -= 2;
            } else if y == 3 {
                y = 2;
            }
            let x = rcx.columns.saturating_sub(width + 6) / 2;
            let element = div().absolute().left(m.width_of(x)).top(m.line_height * y as f32).child(dialog).into_any_element();
            return DialogView::new(self.title.clone(), width, element).at(Place::Whole);
        }
        if let Some((place, caption)) = self.place {
            let lines = place.lines();
            let list = mc_widget::listbox_rows(&self.items, self.top, self.selected, lines, place.cols - 2, t.dialog, t.listbox_focus, m);
            let marks = mc_widget::listbox_scroll_marks(self.items.len(), self.top, self.selected, lines);
            let list = rcx.wheel(list, 0);
            let element = div()
                .absolute()
                .left(m.width_of(place.x))
                .top(m.line_height * place.y as f32)
                .child(mc_widget::compact_dialog(caption, place.cols, place.rows, t.dialog, t.dialog_title, t.shadow, m, list, &marks))
                .into_any_element();
            return DialogView::new(self.title.clone(), place.cols, element).at(Place::Whole);
        }
        // По центру: 12 рядків навколо вибраного.
        let theme = rcx.theme(false);
        let width = rcx.columns.min(60).min(rcx.columns.saturating_sub(6)).max(20);
        let visible = 12usize;
        let start = self.selected.saturating_sub(visible / 2).min(self.items.len().saturating_sub(visible));
        let mut list = div().flex().flex_col();
        for index in start..(start + visible).min(self.items.len()) {
            let style = if index == self.selected { theme.dialog_focus } else { theme.dialog };
            let line = rcx.text(format!(" {} ", pad_right(&mc_text::truncate_left(&self.items[index], width), width)), style, None);
            list = list.child(rcx.row(line, index));
        }
        DialogView::new(self.title.clone(), width, rcx.wheel(list, 0)).keyed((self.items.len(), self.window))
    }

    fn finish(mut self: Box<Self>, end: DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        let mut end = if end == DialogEnd::Done { self.end } else { ChooserEnd::Cancelled };
        // Номер — у первісному списку, з яким діалог відкрили (R-261).
        end = match end {
            ChooserEnd::Chosen(index) => ChooserEnd::Chosen(self.origin.get(index).copied().unwrap_or(index)),
            ChooserEnd::Row(command, index) => ChooserEnd::Row(command, self.origin.get(index).copied().unwrap_or(index)),
            other => other,
        };
        // Звужений список доповнення: номер рядка — у номер варіанта bash.
        if let (ChooserEnd::Chosen(index), ChooserKeys::Completion(filter)) = (end, &self.keys) {
            end = ChooserEnd::Chosen(filter.shown.get(index).copied().unwrap_or(index));
        }
        if let Some(then) = self.then.take() {
            then(shell, end, window, cx);
        }
    }

    dialog_any!();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn доповнення_звужується_за_набраним_словом() {
        let mut filter = CompletionFilter { word: "gi".into(), base: 2, all: vec!["gimp".into(), "git".into(), "git-shell".into(), "gio".into()], shown: vec![] };
        assert_eq!(filter.matching(), vec![0, 1, 2, 3]);
        filter.word.push('t');
        assert_eq!(filter.matching(), vec![1, 2]);
        filter.word.push('x');
        assert!(filter.matching().is_empty());
    }
}
