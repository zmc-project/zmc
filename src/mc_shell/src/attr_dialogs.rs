//! Права й власник файлів (F-3.22, F-3.23; bigjob entities EN-12): Chmod
//! (`chmod_dlg_create`, `chmod.c:295`) і Chown (`chown_dlg_create`,
//! `chown.c:194`). Діалог — на один файл черги позначених; Set застосовує
//! вибір до нього й показує наступний, кнопки «all» — до всієї черги.

use super::*;
use crate::dialog::{Dialog, DialogCx, DialogEnd, DialogKey, DialogView, RenderCx, dialog_any};
use crate::dialog_base::{Widget, WidgetId};
use crate::modal::{CHOWN_ROWS, listbox_top};
use crate::operations::{ChmodMask, ChownWhat};

/// Пара кнопок Chmod (`chmod_dlg_create`, `chmod.c:360`): ліва закінчується на
/// середині діалогу, права починається через знакомісце після неї.
fn button_pair(rcx: &RenderCx, left: WidgetId, right: WidgetId, width: usize, theme: &Theme) -> AnyElement {
    let middle = (width + 6) / 2;
    let x = middle.saturating_sub(rcx.buttons_width(&[left])).saturating_sub(3);
    rcx.button_row_at(&[left, right], x, theme)
}

/// Ряд кнопок Chown (`chown_buttons_create`, `chown.c:161`): ширина ряду — з
/// пробілом після кожної кнопки, включно з останньою.
fn chown_row(rcx: &RenderCx, ids: &[WidgetId], width: usize, theme: &Theme) -> AnyElement {
    let blen = rcx.buttons_width(ids) + 1;
    let x = ((width + 6).saturating_sub(blen) / 2).saturating_sub(3);
    rcx.button_row_at(ids, x, theme)
}

/// Віджети Chmod: 12 прапорців прав (номер — біт у `CHMOD_BITS`), кнопки
/// масок (кілька файлів), Set і Cancel.
const CM_MASK: WidgetId = 12;
const CM_SET: WidgetId = 16;
const CM_CANCEL: WidgetId = 17;

/// Чим скінчився діалог прав.
#[derive(Clone, Copy)]
enum ChmodEnd {
    Set,
    Mask(ChmodMask),
}

pub(crate) struct ChmodDialog {
    /// Черга позначених файлів; MC відкриває діалог по одному на файл.
    queue: Vec<mc_vfs::VfsPath>,
    mode: u32,
    /// Режим, з яким діалог відкрито: Enter без змін нічого не міняє.
    initial: u32,
    /// Зірочки ліворуч від прапорців — які біти беруть кнопки «marked».
    marked: [bool; 12],
    owner: String,
    group: String,
    end: ChmodEnd,
}

impl ChmodDialog {
    pub(crate) fn new(queue: Vec<mc_vfs::VfsPath>, mode: u32, owner: String, group: String) -> Self {
        Self { queue, mode, initial: mode, marked: [false; 12], owner, group, end: ChmodEnd::Set }
    }

    fn end(&mut self, end: ChmodEnd) -> DialogKey {
        self.end = end;
        DialogKey::Done
    }

    fn masks(&self) -> [ChmodMask; 4] {
        [ChmodMask::SetAll, ChmodMask::MarkedAll, ChmodMask::SetMarked, ChmodMask::ClearMarked]
    }
}

impl Dialog for ChmodDialog {
    fn context(&self) -> &'static str {
        "chmod"
    }

    /// Кнопки масок — лише коли позначено більше одного файла.
    fn widgets(&self) -> Vec<Widget> {
        let mut widgets: Vec<Widget> = McShell::CHMOD_BITS.iter().enumerate().map(|(i, (_, label))| Widget::check(i, *label)).collect();
        if self.queue.len() > 1 {
            for (i, label) in ["Set &all", "&Marked all", "S&et marked", "C&lear marked"].into_iter().enumerate() {
                widgets.push(Widget::button(CM_MASK + i, label));
            }
        }
        widgets.extend([Widget::button(CM_SET, "&Set").default(), Widget::button(CM_CANCEL, "&Cancel").cancel()]);
        widgets
    }

    fn toggled(&mut self, id: WidgetId, _: &mut DialogCx) {
        if let Some((bit, _)) = McShell::CHMOD_BITS.get(id) {
            self.mode ^= bit;
        }
    }

    fn pressed(&mut self, id: WidgetId, _: &mut DialogCx) -> DialogKey {
        match id {
            CM_SET => self.end = ChmodEnd::Set,
            _ if (CM_MASK..CM_SET).contains(&id) => self.end = ChmodEnd::Mask(self.masks()[id - CM_MASK]),
            _ => {}
        }
        DialogKey::Pass
    }

    /// Mark (`t`, Insert) — зірочка біта у фокусі; маски — і з палітри.
    fn action(&mut self, action: &dyn gpui::Action, cx: &mut DialogCx) -> DialogKey {
        let any = action.as_any();
        if any.is::<ChmodMark>() {
            if let Some(mark) = cx.focus().and_then(|id| self.marked.get_mut(id)) {
                *mark ^= true;
            }
            DialogKey::Taken
        } else if any.is::<ChmodSetAll>() {
            self.end(ChmodEnd::Mask(ChmodMask::SetAll))
        } else if any.is::<ChmodMarkedAll>() {
            self.end(ChmodEnd::Mask(ChmodMask::MarkedAll))
        } else if any.is::<ChmodSetMarked>() {
            self.end(ChmodEnd::Mask(ChmodMask::SetMarked))
        } else if any.is::<ChmodClearMarked>() {
            self.end(ChmodEnd::Mask(ChmodMask::ClearMarked))
        } else {
            DialogKey::Pass
        }
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let shell = rcx.shell;
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        // Розкладка — `chmod_dlg_create` (`chmod.c:295`): дві рамки поруч,
        // ліворуч «Permission» із дванадцятьма прапорцями і колонкою зірочок,
        // праворуч «File» із чотирма полями.
        let name = self.queue.first().and_then(|path| path.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (perm_inner, file_inner) = shell.chmod_boxes(&name, rcx.columns);
        let width = (perm_inner + file_inner + 5).min(rcx.columns.saturating_sub(6)).max(20);
        let mut perms = div().flex().flex_col();
        for (index, (bit, _)) in McShell::CHMOD_BITS.iter().enumerate() {
            perms = perms.child(
                div()
                    .flex()
                    .child(rcx.text(if self.marked[index] { "*" } else { " " }.to_string(), theme.dialog, None))
                    .child(rcx.checkbox(index, self.mode & bit != 0, &theme)),
            );
        }
        let mut file = div().flex().flex_col();
        for (index, label) in McShell::CHMOD_LABELS.iter().enumerate() {
            let value = match index {
                0 => name.clone(),
                1 => format!("{:o}", self.mode),
                2 => self.owner.clone(),
                _ => self.group.clone(),
            };
            file = file
                .child(rcx.text(format!(" {}", pad_right(label, file_inner - 1)), theme.dialog, Some(file_inner)))
                .child(rcx.text(format!(" {}", pad_right(&mc_text::truncate_middle(&value, file_inner - 1), file_inner - 1)), theme.dialog, Some(file_inner)));
        }
        // Обидві рамки в MC заввишки `BUTTONS_PERM + 2`, тож права
        // добивається порожніми рядками до висоти лівої.
        for _ in McShell::CHMOD_LABELS.len() * 2..McShell::CHMOD_BITS.len() {
            file = file.child(rcx.text(" ".repeat(file_inner), theme.dialog, Some(file_inner)));
        }
        let boxes = div()
            .flex()
            .child(mc_widget::groupbox("Permission", perm_inner + 2, theme.dialog, theme.dialog_title, m, perms.into_any_element()))
            .child(rcx.text(" ".to_string(), theme.dialog, None))
            .child(mc_widget::groupbox("File", file_inner + 2, theme.dialog, theme.dialog_title, m, file.into_any_element()));
        let mut body = div().flex().flex_col().child(boxes);
        // Кнопки масок показуються лише коли позначено більше одного.
        if self.queue.len() > 1 {
            body = body
                .child(separator(width, theme.dialog, m))
                .child(button_pair(rcx, CM_MASK, CM_MASK + 1, width, &theme))
                .child(button_pair(rcx, CM_MASK + 2, CM_MASK + 3, width, &theme));
        }
        let body = body.child(separator(width, theme.dialog, m)).child(button_pair(rcx, CM_SET, CM_CANCEL, width, &theme)).into_any_element();
        // Кілька файлів — більше кнопок (codeReview260927 WGF #66).
        DialogView::new("Chmod command", width, body).at(crate::dialog::Place::Center).keyed(self.queue.len() > 1)
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        match (end, self.end) {
            // Esc посеред черги прав — кінець черги, як його закінчення:
            // накопичені помилки на екран, панель перечитується (MC на Cancel
            // теж оновлює панель).
            (DialogEnd::Cancelled, _) => {
                shell.attrs_abort();
                shell.chmod_finish(cx);
            }
            // Знято зміною сесії: панелі старої не перечитувати (TS-2.2).
            (DialogEnd::Dismissed, _) => {}
            (DialogEnd::Done, ChmodEnd::Set) => shell.chmod_set_current(self.queue, self.mode, self.initial, cx),
            (DialogEnd::Done, ChmodEnd::Mask(kind)) => shell.chmod_apply_mask(kind, self.queue, self.mode, self.marked, cx),
        }
    }

    dialog_any!();
}

/// Чим скінчився діалог власника.
#[derive(Clone, Copy)]
enum ChownEnd {
    Set,
    All(ChownWhat),
}

/// Номер рядка списку груп для миші: рядки користувачів — від нуля.
const GROUP_ROWS: usize = 1 << 30;

pub(crate) struct ChownDialog {
    /// Черга позначених файлів; діалог відкривається по одному на файл.
    queue: Vec<mc_vfs::VfsPath>,
    users: Vec<(u32, String)>,
    groups: Vec<(u32, String)>,
    user: usize,
    group: usize,
    /// Перший видимий рядок кожного списку (`WListbox.top`).
    user_top: usize,
    group_top: usize,
    /// П'ять полів правої рамки для поточного файлу.
    info: [String; 5],
    end: ChownEnd,
}

impl ChownDialog {
    pub(crate) fn new(queue: Vec<mc_vfs::VfsPath>, users: Vec<(u32, String)>, groups: Vec<(u32, String)>, user: usize, group: usize, info: [String; 5]) -> Self {
        Self {
            queue,
            users,
            groups,
            user,
            group,
            user_top: listbox_top(0, user, CHOWN_ROWS),
            group_top: listbox_top(0, group, CHOWN_ROWS),
            info,
            end: ChownEnd::Set,
        }
    }

    fn step(&mut self, on_group: bool, delta: isize) {
        if on_group {
            let count = self.groups.len().max(1) as isize;
            self.group = (self.group as isize + delta).rem_euclid(count) as usize;
            self.group_top = listbox_top(self.group_top, self.group, CHOWN_ROWS);
        } else {
            let count = self.users.len().max(1) as isize;
            self.user = (self.user as isize + delta).rem_euclid(count) as usize;
            self.user_top = listbox_top(self.user_top, self.user, CHOWN_ROWS);
        }
    }

    /// PgUp, PgDn, Home, End — без кола, до краю списку (`WListbox`).
    fn jump(&mut self, on_group: bool, delta: isize) {
        let (index, top, count) = if on_group {
            (&mut self.group, &mut self.group_top, self.groups.len())
        } else {
            (&mut self.user, &mut self.user_top, self.users.len())
        };
        let last = count.saturating_sub(1) as isize;
        *index = (*index as isize).saturating_add(delta).clamp(0, last) as usize;
        *top = listbox_top(*top, *index, CHOWN_ROWS);
    }

    fn end(&mut self, end: ChownEnd) -> DialogKey {
        self.end = end;
        DialogKey::Done
    }

    fn ids(&self) -> (u32, u32) {
        (self.users[self.user].0, self.groups[self.group].0)
    }
}

/// Віджети Chown: списки користувачів і груп, кнопки «all» (кілька файлів),
/// Set і Cancel.
const CO_USERS: WidgetId = 0;
const CO_GROUPS: WidgetId = 1;
const CO_ALL: WidgetId = 2;
const CO_SET: WidgetId = 5;
const CO_CANCEL: WidgetId = 6;

impl Dialog for ChownDialog {
    fn context(&self) -> &'static str {
        "chown"
    }

    fn widgets(&self) -> Vec<Widget> {
        let mut widgets = vec![Widget::list(CO_USERS), Widget::list(CO_GROUPS)];
        if self.queue.len() > 1 {
            for (i, label) in ["Set &all", "Set &groups", "Set &users"].into_iter().enumerate() {
                widgets.push(Widget::button(CO_ALL + i, label));
            }
        }
        widgets.extend([Widget::button(CO_SET, "&Set").default(), Widget::button(CO_CANCEL, "&Cancel").cancel()]);
        widgets
    }

    /// Стрілки — у списку у фокусі, по колу; сторінка — висота списку без
    /// рядка.
    fn list_key(&mut self, list: WidgetId, keystroke: &gpui::Keystroke, _: &mut DialogCx) -> DialogKey {
        // Лише список у фокусі (база): на кнопках стрілки належать діалогу
        // (R-171).
        let on_group = list == CO_GROUPS;
        let page = CHOWN_ROWS.saturating_sub(1).max(1) as isize;
        match keystroke.key.as_str() {
            "up" => self.step(on_group, -1),
            "down" => self.step(on_group, 1),
            "pageup" => self.jump(on_group, -page),
            "pagedown" => self.jump(on_group, page),
            "home" => self.jump(on_group, isize::MIN),
            "end" => self.jump(on_group, isize::MAX),
            _ => return DialogKey::Pass,
        }
        DialogKey::Taken
    }

    fn pressed(&mut self, id: WidgetId, _: &mut DialogCx) -> DialogKey {
        self.end = match id {
            CO_ALL => ChownEnd::All(ChownWhat::Both),
            3 => ChownEnd::All(ChownWhat::Group),
            4 => ChownEnd::All(ChownWhat::User),
            _ => ChownEnd::Set,
        };
        DialogKey::Pass
    }

    /// Кнопки «all» — і з палітри.
    fn action(&mut self, action: &dyn gpui::Action, _: &mut DialogCx) -> DialogKey {
        let any = action.as_any();
        if any.is::<ChownSetAll>() {
            self.end(ChownEnd::All(ChownWhat::Both))
        } else if any.is::<ChownSetGroups>() {
            self.end(ChownEnd::All(ChownWhat::Group))
        } else if any.is::<ChownSetUsers>() {
            self.end(ChownEnd::All(ChownWhat::User))
        } else {
            DialogKey::Pass
        }
    }

    /// Клік — фокус на цьому списку й вибір рядка; подвійний — Set
    /// (`listbox_do_action`).
    fn click_row(&mut self, index: usize, clicks: usize, cx: &mut DialogCx) -> DialogKey {
        if index >= GROUP_ROWS {
            cx.set_focus(CO_GROUPS);
            self.group = index - GROUP_ROWS;
            self.group_top = listbox_top(self.group_top, self.group, CHOWN_ROWS);
        } else {
            cx.set_focus(CO_USERS);
            self.user = index;
            self.user_top = listbox_top(self.user_top, self.user, CHOWN_ROWS);
        }
        if clicks >= 2 { self.end(ChownEnd::Set) } else { DialogKey::Taken }
    }

    fn wheel(&mut self, part: usize, up: bool, cx: &mut DialogCx) -> DialogKey {
        let on_group = part == 1;
        cx.set_focus(if on_group { CO_GROUPS } else { CO_USERS });
        let (current, len) = if on_group { (self.group, self.groups.len()) } else { (self.user, self.users.len()) };
        if up && current > 0 {
            self.step(on_group, -1);
        } else if !up && current + 1 < len {
            self.step(on_group, 1);
        }
        DialogKey::Taken
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        // Розкладка — `chown_dlg_create` (`chown.c:194`): три рамки завширшки
        // `GW = 21` і заввишки `GH = 12`, тобто десять рядків вмісту;
        // `cols = GW * 3 + 2 + 6` мінус відступи (`PX = 3`).
        const GW: usize = 21;
        const ROWS: usize = CHOWN_ROWS;
        let width = (GW * 3 + 2).min(rcx.columns.saturating_sub(6)).max(20);
        // `listbox_draw`: колонка 0 порожня, текст із колонки 1 на `cols - 2`,
        // виділення — `dselfocus` у фокусі, `dselnormal` поза ним.
        let list = |items: &Vec<(u32, String)>, selected: usize, top: usize, active: bool, base: usize| {
            let mut col = div().flex().flex_col();
            for row in 0..ROWS {
                let index = top + row;
                let style = if index == selected { if active { theme.listbox_focus } else { theme.dialog_focus } } else { theme.dialog };
                let text = items.get(index).map(|(_, name)| mc_text::truncate_middle(name, GW - 4)).unwrap_or_default();
                let line = rcx.text(pad_right(&format!(" {text}"), GW - 2), style, Some(GW - 2));
                col = col.child(if index < items.len() { rcx.row(line, base + index) } else { line });
            }
            col.into_any_element()
        };
        // `listbox_drawscroll`: смуга поверх правої рамки — `^` згори, якщо
        // список прокручено, `v` знизу, якщо є ще, і `*` на відносній позиції
        // поточного.
        let scrollbar = |len: usize, selected: usize, top: usize| {
            let mut marks = div().absolute().top(m.line_height).left(m.width_of(GW - 1));
            if len <= ROWS {
                return marks.into_any_element();
            }
            let star = 1 + selected * (ROWS - 2) / len;
            for row in 0..ROWS {
                let mark = if row == 0 && top > 0 {
                    Some("^")
                } else if row == ROWS - 1 && top + ROWS != len {
                    Some("v")
                } else if row == star && row > 0 && row < ROWS - 1 {
                    Some("*")
                } else {
                    None
                };
                marks = marks.child(div().h(m.line_height).when_some(mark, |d, mark| d.child(rcx.text(mark.to_string(), theme.dialog, Some(1)))));
            }
            marks.into_any_element()
        };
        let mut file = div().flex().flex_col();
        for (index, label) in McShell::CHOWN_LABELS.iter().enumerate() {
            file = file
                .child(rcx.text(format!(" {}", pad_right(label, GW - 3)), theme.dialog, Some(GW - 2)))
                .child(rcx.text(format!(" {}", pad_right(&mc_text::truncate_middle(&self.info[index], GW - 4), GW - 3)), theme.dialog, Some(GW - 2)));
        }
        let boxes = div()
            .flex()
            .child(rcx.wheel(
                div()
                    .relative()
                    .child(mc_widget::groupbox("User name", GW, theme.dialog, theme.dialog_title, m, list(&self.users, self.user, self.user_top, rcx.focused(CO_USERS), 0)))
                    .child(scrollbar(self.users.len(), self.user, self.user_top)),
                0,
            ))
            .child(rcx.text(" ".to_string(), theme.dialog, None))
            .child(rcx.wheel(
                div()
                    .relative()
                    .child(mc_widget::groupbox("Group name", GW, theme.dialog, theme.dialog_title, m, list(&self.groups, self.group, self.group_top, rcx.focused(CO_GROUPS), GROUP_ROWS)))
                    .child(scrollbar(self.groups.len(), self.group, self.group_top)),
                1,
            ))
            .child(rcx.text(" ".to_string(), theme.dialog, None))
            .child(mc_widget::groupbox("File", GW, theme.dialog, theme.dialog_title, m, file.into_any_element()));
        let mut body = div().flex().flex_col().child(boxes);
        if self.queue.len() > 1 {
            body = body.child(separator(width, theme.dialog, m)).child(chown_row(rcx, &[CO_ALL, CO_ALL + 1, CO_ALL + 2], width, &theme));
        }
        let body = body.child(separator(width, theme.dialog, m)).child(chown_row(rcx, &[CO_SET, CO_CANCEL], width, &theme)).into_any_element();
        DialogView::new("Chown command", width, body).at(crate::dialog::Place::Center).keyed(self.queue.len() > 1)
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        let (uid, gid) = self.ids();
        match (end, self.end) {
            (DialogEnd::Cancelled, _) => {
                shell.attrs_abort();
                shell.chown_finish(cx);
            }
            (DialogEnd::Dismissed, _) => {}
            (DialogEnd::Done, ChownEnd::Set) => shell.chown_set_current(self.queue, uid, gid, cx),
            (DialogEnd::Done, ChownEnd::All(what)) => {
                let uid = matches!(what, ChownWhat::Both | ChownWhat::User).then_some(uid);
                let gid = matches!(what, ChownWhat::Both | ChownWhat::Group).then_some(gid);
                shell.chown_apply_all(self.queue, uid, gid, cx);
            }
        }
    }

    dialog_any!();
}
