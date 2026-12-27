//! Палітра команд (B-215, DR-522, SPEC §65): дерево всіх команд, що діють у
//! цьому місці, за групами, з фільтром за системною назвою й описом. Над екраном
//! файла — команди екрана й ті команди реєстру, що над ним діють (FS-2.2);
//! на панелях — усі команди реєстру з формою клавіші. Запуск — тим самим
//! шляхом, що пункт меню, і ходом журналу з позначкою `palette`.

use mc_text::pad_right;

use super::*;
use crate::dialog::{DialogKey, DialogView, RenderCx, dialog_any};

/// Рядків дерева у вікні.
const LIST_ROWS: usize = 16;
/// Ширина вмісту вікна.
const COLS: usize = 64;

struct PaletteCommand {
    name: String,
    key: Option<String>,
    description: String,
    /// Де команда в меню: `File > Delete permanently`.
    menu: Option<String>,
    action: Box<dyn gpui::Action>,
}

struct PaletteGroup {
    name: String,
    commands: Vec<PaletteCommand>,
    open: bool,
}

/// Рядок дерева: група чи команда групи.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Row {
    Group(usize),
    Command(usize, usize),
}

pub(crate) struct PaletteDialog {
    groups: Vec<PaletteGroup>,
    filter: String,
    selected: usize,
    top: usize,
    run: Option<(usize, usize)>,
}

/// Кожне слово фільтра — підрядок назви чи опису, без регістру (CP-2.2).
fn matches(words: &[String], cmd: &PaletteCommand) -> bool {
    let (name, description) = (cmd.name.to_lowercase(), cmd.description.to_lowercase());
    words.iter().all(|word| name.contains(word.as_str()) || description.contains(word.as_str()))
}

impl PaletteDialog {
    fn words(&self) -> Vec<String> {
        self.filter.split_whitespace().map(str::to_lowercase).collect()
    }

    /// Видимі рядки: без фільтра — групи й команди розгорнутих; з фільтром —
    /// лише команди, що збіглися, під своїми групами; порожні групи сховано.
    /// Порядок дерева не міняється.
    fn rows(&self) -> Vec<Row> {
        let words = self.words();
        let mut rows = Vec::new();
        for (g, group) in self.groups.iter().enumerate() {
            if words.is_empty() {
                rows.push(Row::Group(g));
                if group.open {
                    rows.extend((0..group.commands.len()).map(|c| Row::Command(g, c)));
                }
                continue;
            }
            let found: Vec<Row> = group.commands.iter().enumerate().filter(|(_, cmd)| matches(&words, cmd)).map(|(c, _)| Row::Command(g, c)).collect();
            if !found.is_empty() {
                rows.push(Row::Group(g));
                rows.extend(found);
            }
        }
        rows
    }

    fn current(&self) -> Option<Row> {
        self.rows().get(self.selected).copied()
    }

    fn select(&mut self, row: Row) {
        if let Some(index) = self.rows().iter().position(|r| *r == row) {
            self.selected = index;
        }
        self.clamp();
    }

    fn clamp(&mut self) {
        let len = self.rows().len();
        self.selected = self.selected.min(len.saturating_sub(1));
        if self.selected < self.top {
            self.top = self.selected;
        }
        if self.selected >= self.top + LIST_ROWS {
            self.top = self.selected + 1 - LIST_ROWS;
        }
        self.top = self.top.min(len.saturating_sub(LIST_ROWS));
    }

    /// Фільтр змінився: курсор лишається на тій самій команді, якщо її видно,
    /// інакше — на першій знайденій, щоб Enter одразу її запускав; без
    /// фільтра — і на групі.
    fn refilter(&mut self, before: Option<Row>) {
        let rows = self.rows();
        let filtered = !self.filter.trim().is_empty();
        self.selected = before
            .filter(|row| !filtered || matches!(row, Row::Command(..)))
            .and_then(|row| rows.iter().position(|r| *r == row))
            .or_else(|| rows.iter().position(|r| matches!(r, Row::Command(..))))
            .unwrap_or(0);
        self.top = 0;
        self.clamp();
    }

    /// Вправо чи Enter на групі — у групу: згорнуту розгорнути, розгорнуту —
    /// на її першу команду.
    fn enter_group(&mut self, g: usize) {
        if self.filter.trim().is_empty() && !self.groups[g].open {
            self.groups[g].open = true;
        } else if !self.groups[g].commands.is_empty() {
            self.selected += 1;
        }
        self.clamp();
    }

    /// Enter: команда — запуск, група — у групу.
    fn activate(&mut self) -> DialogKey {
        match self.current() {
            Some(Row::Command(g, c)) => {
                self.run = Some((g, c));
                DialogKey::Done
            }
            Some(Row::Group(g)) => {
                self.enter_group(g);
                DialogKey::Taken
            }
            None => DialogKey::Taken,
        }
    }

    fn edit_filter(&mut self, edit: impl FnOnce(&mut String)) -> DialogKey {
        let before = self.current();
        edit(&mut self.filter);
        self.refilter(before);
        DialogKey::Taken
    }

    /// Рядок під списком: опис команди і місце в меню, для групи — скільки в
    /// ній команд.
    fn status(&self) -> (String, String) {
        match self.current() {
            Some(Row::Command(g, c)) => {
                let cmd = &self.groups[g].commands[c];
                (cmd.description.clone(), cmd.menu.as_ref().map(|menu| format!("Menu: {menu}")).unwrap_or_default())
            }
            Some(Row::Group(g)) => (format!("{} commands", self.groups[g].commands.len()), String::new()),
            None => ("No commands match the filter".into(), String::new()),
        }
    }

    fn row_text(&self, row: Row, width: usize) -> String {
        match row {
            Row::Group(g) => {
                let group = &self.groups[g];
                let open = group.open || !self.filter.trim().is_empty();
                format!(" {} {}", if open { "-" } else { "+" }, group.name)
            }
            Row::Command(g, c) => {
                let cmd = &self.groups[g].commands[c];
                let key = cmd.key.clone().unwrap_or_default();
                let name = mc_text::truncate_middle(&cmd.name, width.saturating_sub(key.chars().count() + 7));
                let gap = width.saturating_sub(5 + name.chars().count() + key.chars().count() + 1);
                format!("     {name}{}{key} ", " ".repeat(gap))
            }
        }
    }
}

impl crate::dialog::Dialog for PaletteDialog {
    /// Без віджетів: стрілки, Enter і набір фільтра діалог бере сам.
    fn key(&mut self, keystroke: &gpui::Keystroke, _: &mut crate::dialog::DialogCx) -> DialogKey {
        let m = &keystroke.modifiers;
        if m.alt || m.control || m.platform {
            return DialogKey::Pass;
        }
        let len = self.rows().len();
        match keystroke.key.as_str() {
            "up" => self.selected = self.selected.saturating_sub(1),
            "down" => self.selected += 1,
            "pageup" => self.selected = self.selected.saturating_sub(LIST_ROWS - 1),
            "pagedown" => self.selected += LIST_ROWS - 1,
            "home" => self.selected = 0,
            "end" => self.selected = len.saturating_sub(1),
            "right" => {
                if let Some(Row::Group(g)) = self.current() {
                    self.enter_group(g);
                }
            }
            // Вліво — назад: з команди на її групу, розгорнуту групу згорнути.
            "left" => match self.current() {
                Some(Row::Command(g, _)) => self.select(Row::Group(g)),
                Some(Row::Group(g)) if self.filter.trim().is_empty() => self.groups[g].open = false,
                _ => {}
            },
            "backspace" => return self.edit_filter(|filter| { filter.pop(); }),
            "enter" => return self.activate(),
            _ => {
                let Some(ch) = keystroke.key_char.as_deref().and_then(|text| text.chars().next()).filter(|ch| !ch.is_control()) else {
                    return DialogKey::Pass;
                };
                return self.edit_filter(|filter| filter.push(ch));
            }
        }
        self.clamp();
        DialogKey::Taken
    }

    /// Enter і Esc — клавіші бази `[dialog]`; пробіл (`DialogToggle`) —
    /// роздільник слів фільтра.
    fn action(&mut self, action: &dyn gpui::Action, _: &mut crate::dialog::DialogCx) -> DialogKey {
        if action.as_any().is::<DialogOk>() {
            return self.activate();
        }
        if action.as_any().is::<DialogCancel>() {
            return DialogKey::Cancelled;
        }
        if action.as_any().is::<DialogToggle>() {
            return self.edit_filter(|filter| filter.push(' '));
        }
        DialogKey::Taken
    }

    fn click_row(&mut self, index: usize, clicks: usize, _: &mut crate::dialog::DialogCx) -> DialogKey {
        self.selected = index;
        self.clamp();
        if clicks >= 2 { self.activate() } else { DialogKey::Taken }
    }

    fn wheel(&mut self, _: usize, up: bool, _: &mut crate::dialog::DialogCx) -> DialogKey {
        self.selected = if up { self.selected.saturating_sub(1) } else { self.selected + 1 };
        self.clamp();
        DialogKey::Taken
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let width = COLS.min(rcx.columns.saturating_sub(6)).max(30);
        let rows = self.rows();
        let texts: Vec<String> = rows.iter().map(|row| self.row_text(*row, width)).collect();
        let list = mc_widget::listbox_rows(&texts, self.top, self.selected, LIST_ROWS, width + 2, theme.dialog, theme.listbox_focus, m);
        let filter = format!("Filter: {}", self.filter);
        let (description, menu) = self.status();
        let line = |text: &str| rcx.text(pad_right(&mc_text::truncate_middle(text, width), width), theme.dialog, Some(width));
        let body = div()
            .flex()
            .flex_col()
            .child(rcx.text(pad_right(&filter, width), theme.input, Some(width)))
            .child(mc_widget::separator(width, theme.dialog, m))
            .child(div().flex().ml(-m.cell_width).child(rcx.wheel(list, 0)))
            .child(mc_widget::separator(width, theme.dialog, m))
            .child(line(&description))
            .child(line(&menu))
            .into_any_element();
        DialogView::new("Commands", width, body).at(crate::dialog::Place::Center)
    }

    fn finish(self: Box<Self>, end: crate::dialog::DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        let (Some((g, c)), crate::dialog::DialogEnd::Done) = (self.run, end) else { return };
        let cmd = &self.groups[g].commands[c];
        // Часто шукана команда — кандидат на клавішу: хід із позначкою.
        crate::moves::command("palette", &cmd.name);
        shell.dispatch_screen_action(cmd.action.boxed_clone(), window, cx);
    }

    dialog_any!();
}

impl McShell {
    /// Ctl-F9 і пункт «All commands» меню Command (B-215).
    pub(crate) fn command_palette(&mut self, _: &CommandPalette, _w: &mut Window, cx: &mut Context<Self>) {
        let place = self.screen_place();
        let menus = self.menus();
        let menu_of = |action: &dyn gpui::Action| {
            menus.iter().find_map(|menu| {
                menu.items.iter().find_map(|item| match item {
                    crate::menu::Item::Entry { label, action: item, .. } if item.partial_eq(action) => {
                        Some(format!("{} > {}", mc_text::strip_hotkey(menu.title), mc_text::strip_hotkey(label)))
                    }
                    _ => None,
                })
            })
        };
        let command = |name: &str, action: Box<dyn gpui::Action>, description: String| PaletteCommand {
            name: name.to_string(),
            key: crate::keyplace::key(action.as_ref(), &place),
            menu: menu_of(action.as_ref()),
            description,
            action,
        };
        let mut groups = Vec::new();
        // Над екраном файла — його команди першою групою, далі команди
        // реєстру, що над ним — дії екрана й вікна (FS-2.2).
        let screen = self.input_layer().screen();
        let screen_commands: Vec<_> = crate::keyplace::screen_commands().into_iter().filter(|c| Some(c.layer()) == screen).collect();
        if let Some(first) = screen_commands.first() {
            let title = first.screen_name();
            let mut commands: Vec<PaletteCommand> = screen_commands
                .iter()
                .filter_map(|c| crate::keyplace::action(c.context, &c.name).map(|action| (c, action)))
                .map(|(c, action)| {
                    let menu = menu_of(action.as_ref());
                    PaletteCommand { name: c.name.clone(), key: c.key.clone(), description: String::new(), menu, action }
                })
                .collect();
            commands.dedup_by(|a, b| a.name == b.name);
            let mut chars = title.chars();
            let name = chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default();
            groups.push(PaletteGroup { name, commands, open: true });
        }
        for (group, specs) in mc_cmd::registry::groups() {
            let commands: Vec<PaletteCommand> = specs
                .into_iter()
                .filter(|spec| spec.bare && (screen.is_none() || crate::open::stages::GLOBAL_WINDOW.contains(&spec.name.as_str())))
                .filter_map(|spec| crate::keyplace::action("filemanager", &spec.name).map(|action| command(&spec.name, action, spec.description)))
                .collect();
            if !commands.is_empty() {
                groups.push(PaletteGroup { name: group.to_string(), commands, open: false });
            }
        }
        self.show_dialog(PaletteDialog { groups, filter: String::new(), selected: 0, top: 0, run: None });
        cx.notify();
    }
}
