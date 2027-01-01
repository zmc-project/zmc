//! Hotlist каталогів (F-2.12, I-11.11) — `hotlist.c` MC: дерево груп і
//! записів, діалог «Directory hotlist» з рядком шляху й кнопками,
//! переміщення «Moving …», додавання поточного каталогу, нового запису чи
//! групи, видалення.

use super::*;
use mc_config::hotlist::{Anchor, Node, Op};
use mc_widget::Input;

use crate::dialog::{Dialog, DialogCx, DialogEnd, DialogKey, RenderCx};
use crate::dialog_base::{Escape, Widget, WidgetId};
use crate::modals::Ticket;

/// `UX` у `hotlist.c`: вміст діалогу починається з колонки 3.
const UX: usize = 3;

/// Віджети — лише кнопки режиму, з `H_BUTTON` (номер у `buttons()`): список
/// фокуса не бере, його клавіші діють завжди (I-11.11a).
const H_BUTTON: WidgetId = 1;

/// Позиція списку в групі дерева.
#[derive(Clone, Debug, Default)]
pub(crate) struct ListView {
    /// Індекси груп від кореня (`current_group`).
    pub path: Vec<usize>,
    pub current: usize,
    pub top: usize,
}

/// Рядок списку: `..` групи або дитина за індексом (коментарі не видно).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    DotDot,
    Child(usize),
}

/// Переміщення запису (`init_movelist`).
#[derive(Clone, Debug)]
pub(crate) struct MoveState {
    /// Група, де лежить запис, і його індекс у ній.
    pub from: Vec<usize>,
    pub index: usize,
    pub label: String,
    pub view: ListView,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct HotlistDialog {
    pub view: ListView,
    pub moving: Option<MoveState>,
    /// «Active VFS directories» (`LIST_VFSLIST`, B-045): той самий діалог,
    /// що в MC, — список архівів у кеші й серверів SFTP замість дерева.
    pub vfs: Option<Vec<String>>,
}

impl HotlistDialog {
    /// Список, що зараз на екрані: головний чи список переміщення.
    pub(crate) fn view_mut(&mut self) -> &mut ListView {
        match self.moving.as_mut() {
            Some(moving) => &mut moving.view,
            None => &mut self.view,
        }
    }
}

/// Куди ставити новий запис (`listbox_append_t`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    After,
    Before,
}

/// Місце кнопки діалогу (`hotlist_but`): рядок і колонка.
struct Button {
    row: usize,
    x: usize,
}

/// `init_i18n_stuff`: кнопки рядка йдуть підряд через одне знакомісце,
/// `Cancel` притиснута праворуч; діалог не вужчий за найдовший рядок.
fn arrange(buttons: &[(usize, &'static str, bool)], cols: usize) -> (usize, Vec<Button>) {
    let len = |label: &str, default: bool| mc_widget::button_width(label, default);
    let mut widths = [0usize; 2];
    for (row, label, default) in buttons {
        widths[*row] += len(label, *default) + 1;
    }
    let cols = cols.max(widths[0].saturating_sub(1)).max(widths[1].saturating_sub(1));
    let mut cur_x = [0usize; 2];
    let mut out = Vec::new();
    for (i, (row, label, default)) in buttons.iter().enumerate() {
        let w = len(label, *default);
        let cancel = *label == "&Cancel";
        let first = i == 0 || buttons[i - 1].0 != *row;
        let x = if first {
            0
        } else if cancel {
            cols - w - 6
        } else {
            cur_x[*row]
        };
        cur_x[*row] += w + 1;
        out.push(Button { row: *row, x });
    }
    (cols, out)
}

const HOTLIST_BUTTONS: [(usize, &str, bool); 8] = [
    (0, "Change &to", true),
    (0, "&Add current", false),
    (0, "&Up", false),
    (0, "&Cancel", false),
    (1, "New &group", false),
    (1, "New &entry", false),
    (1, "&Remove", false),
    (1, "&Move", false),
];

const VFSLIST_BUTTONS: [(usize, &str, bool); 4] = [
    (0, "Change &to", true),
    (0, "&Free VFSs now", false),
    (0, "&Refresh", false),
    (0, "&Cancel", false),
];

/// Номер кнопки за підписом — той самий у кожному режимі (hotlist, VFS,
/// переміщення): фокус, що переходить між режимами, лягає на ту саму кнопку,
/// а не на чужу з тим самим місцем у таблиці (R-257).
fn button_id(label: &str) -> WidgetId {
    const ALL: [&str; 12] = ["Change &to", "&Add current", "&Up", "&Cancel", "New &group", "New &entry", "&Remove", "&Move", "&Free VFSs now", "&Refresh", "&Insert", "A&ppend"];
    H_BUTTON + ALL.iter().position(|known| *known == label).unwrap_or(ALL.len())
}

/// «Change to» — типова кнопка кожного режиму: на ній виділення стоїть при
/// показі й повертається після кожної дії (I-11.11a).
fn change_to() -> WidgetId {
    button_id("Change &to")
}

const MOVELIST_BUTTONS: [(usize, &str, bool); 5] = [
    (0, "Change &to", true),
    (0, "&Up", false),
    (0, "&Cancel", false),
    (1, "&Insert", false),
    (1, "A&ppend", false),
];

/// Група дерева за шляхом.
pub(crate) fn group<'a>(nodes: &'a [Node], path: &[usize]) -> &'a [Node] {
    let mut nodes = nodes;
    for &i in path {
        match nodes.get(i) {
            Some(Node::Group { children, .. }) => nodes = children,
            _ => return &[],
        }
    }
    nodes
}

/// Назва групи для рамки: корінь — `Top level group`.
fn group_label(nodes: &[Node], path: &[usize]) -> String {
    let Some((&last, parent)) = path.split_last() else {
        return "Top level group".into();
    };
    group(nodes, parent)
        .get(last)
        .map(|n| n.label().to_string())
        .unwrap_or_default()
}

/// Рядки списку групи (`fill_listbox`): `..` поза коренем, групи зі
/// стрілкою `->`, записи назвою.
pub(crate) fn rows(nodes: &[Node], path: &[usize]) -> Vec<(Row, String)> {
    let mut out = Vec::new();
    if !path.is_empty() {
        out.push((Row::DotDot, "..".to_string()));
    }
    for (i, node) in group(nodes, path).iter().enumerate() {
        match node {
            Node::Group { label, .. } => out.push((Row::Child(i), format!("->{label}"))),
            Node::Entry { label, .. } => out.push((Row::Child(i), label.clone())),
            Node::Comment(_) => {}
        }
    }
    out
}

impl ListView {
    fn clamp(&mut self, len: usize, lines: usize) {
        self.current = self.current.min(len.saturating_sub(1));
        if self.current < self.top {
            self.top = self.current;
        } else if lines > 0 && self.current >= self.top + lines {
            self.top = self.current + 1 - lines;
        }
    }

    fn row(&self, nodes: &[Node]) -> Option<Row> {
        rows(nodes, &self.path).get(self.current).map(|(row, _)| *row)
    }

    /// Вхід у групу — список з початку (`fill_listbox`).
    fn enter(&mut self, index: usize) {
        self.path.push(index);
        self.current = 0;
        self.top = 0;
    }

    fn up(&mut self) {
        if self.path.pop().is_some() {
            self.current = 0;
            self.top = 0;
        }
    }
}

/// Рядків у списку головного діалогу: `lines - 10` рамки групи мінус два;
/// у списку VFS кнопки в один рядок — на рядок більше (`dh`).
fn hotlist_lines(screen_rows: usize, moving: bool, vfs: bool) -> usize {
    let lines = if moving { screen_rows.saturating_sub(6) } else { screen_rows.saturating_sub(2) };
    let group_rows = if moving {
        lines.saturating_sub(7)
    } else if vfs {
        lines.saturating_sub(9)
    } else {
        lines.saturating_sub(10)
    };
    group_rows.saturating_sub(2)
}

impl HotlistDialog {
    fn buttons(&self) -> &'static [(usize, &'static str, bool)] {
        if self.moving.is_some() {
            &MOVELIST_BUTTONS
        } else if self.vfs.is_some() {
            &VFSLIST_BUTTONS
        } else {
            &HOTLIST_BUTTONS
        }
    }

    /// Ширина вмісту діалогу (`init_i18n_stuff (…, COLS - 6)` мінус рамки).
    fn width(&self, columns: usize) -> usize {
        arrange(self.buttons(), columns.saturating_sub(6)).0 - 6
    }

    fn title(&self) -> String {
        match &self.moving {
            Some(moving) => format!("Moving {}", moving.label),
            None if self.vfs.is_some() => "Active VFS directories".into(),
            None => "Directory hotlist".into(),
        }
    }

    /// Рядки списку діалогу.
    fn texts(&self, nodes: &[Node]) -> Vec<String> {
        match (&self.vfs, &self.moving) {
            (Some(paths), _) => paths.clone(),
            (None, moving) => {
                let view = moving.as_ref().map_or(&self.view, |mv| &mv.view);
                rows(nodes, &view.path).into_iter().map(|(_, text)| text).collect()
            }
        }
    }

    fn lines(&self, screen_rows: usize) -> usize {
        hotlist_lines(screen_rows, self.moving.is_some(), self.vfs.is_some())
    }

    /// Клавіші списку «Active VFS directories».
    fn vfs_key(&mut self, key: &str, lines: usize) -> DialogKey {
        let len = self.vfs.as_ref().map_or(0, Vec::len);
        let view = &mut self.view;
        match key {
            "up" => view.current = if view.current == 0 { len.saturating_sub(1) } else { view.current - 1 },
            "down" => view.current = if view.current + 1 >= len { 0 } else { view.current + 1 },
            "pageup" => view.current = view.current.saturating_sub(lines.saturating_sub(1)),
            "pagedown" => view.current += lines.saturating_sub(1),
            "home" => view.current = 0,
            "end" => view.current = len.saturating_sub(1),
            _ => return DialogKey::Pass,
        }
        self.view.clamp(len, lines);
        DialogKey::Taken
    }

    /// Кнопка з підписом `label` (`hotlist_button_callback`).
    fn button(&mut self, label: &str, cx: &mut DialogCx) -> DialogKey {
        let input = |kind: HotlistInputKind, cx: &mut DialogCx| {
            cx.after(move |shell, window, cx| {
                shell.open_hotlist_input(kind, window);
                cx.notify();
            });
            DialogKey::Taken
        };
        match label {
            "Change &to" => self.enter(cx),
            "&Up" => {
                self.view_mut().up();
                DialogKey::Taken
            }
            "&Cancel" => self.cancel(cx),
            "&Add current" => input(HotlistInputKind::AddCurrent, cx),
            "New &group" => input(HotlistInputKind::NewGroup, cx),
            "New &entry" => input(HotlistInputKind::NewEntry, cx),
            "&Remove" => self.remove(cx),
            "&Move" => {
                self.start_move(&cx.shell.hotlist);
                DialogKey::Taken
            }
            "&Insert" => self.finish_move(Place::Before, cx),
            "A&ppend" => self.finish_move(Place::After, cx),
            "&Free VFSs now" => {
                cx.after(|shell, _, cx| shell.vfs_list_refresh(true, cx));
                DialogKey::Taken
            }
            "&Refresh" => {
                cx.after(|shell, _, cx| shell.vfs_list_refresh(false, cx));
                DialogKey::Taken
            }
            _ => DialogKey::Pass,
        }
    }

    /// Enter і «Change to»: запис — перейти (або завершити переміщення),
    /// група — увійти, `..` — вгору.
    fn enter(&mut self, cx: &mut DialogCx) -> DialogKey {
        // «Change to» у списку VFS — перейти туди панеллю.
        if let Some(paths) = &self.vfs {
            let Some(directory) = paths.get(self.view.current).cloned() else {
                return DialogKey::Taken;
            };
            cx.after(move |shell, _, cx| shell.vfs_cd(&directory, cx));
            return DialogKey::Done;
        }
        let shell: &McShell = cx.shell;
        let moving = self.moving.is_some();
        let view = self.view_mut();
        match view.row(&shell.hotlist) {
            Some(Row::DotDot) | None => view.up(),
            Some(Row::Child(i)) => match group(&shell.hotlist, &view.path).get(i) {
                Some(Node::Group { .. }) => view.enter(i),
                Some(Node::Entry { directory, .. }) if !moving => {
                    let directory = directory.clone();
                    cx.after(move |shell, _, cx| shell.hotlist_cd(&directory, cx));
                    return DialogKey::Done;
                }
                Some(Node::Entry { .. }) => return self.finish_move(Place::After, cx),
                _ => {}
            },
        }
        DialogKey::Taken
    }

    /// Cancel: зі списку переміщення — назад до hotlist, як Esc і
    /// `finish_move`, інакше закрити.
    fn cancel(&mut self, _: &mut DialogCx) -> DialogKey {
        if self.moving.take().is_some() {
            DialogKey::Taken
        } else {
            DialogKey::Cancelled
        }
    }

    /// `remove_from_hotlist`: `..` не видаляється; з `confirm hotlist delete`
    /// — запитання, непорожня група — завжди запитання.
    fn remove(&mut self, cx: &mut DialogCx) -> DialogKey {
        let shell: &McShell = cx.shell;
        let path = self.view.path.clone();
        let Some(Row::Child(index)) = self.view.row(&shell.hotlist) else {
            return DialogKey::Taken;
        };
        let Some(node) = group(&shell.hotlist, &path).get(index) else {
            return DialogKey::Taken;
        };
        let label = mc_text::truncate_middle(node.label(), 30);
        let non_empty = matches!(node, Node::Group { children, .. } if !children.is_empty());
        let confirmed_entry = shell.conf.config().confirm.hotlist_delete;
        let text = if confirmed_entry {
            Some(format!("Are you sure you want to remove entry \"{label}\"?"))
        } else if non_empty {
            Some(format!("Group \"{label}\" is not empty.\nRemove it?"))
        } else {
            None
        };
        let ticket = cx.ticket;
        // Що видаляти — вузол, про який питають, а не номер рядка: поки
        // питання висить, інше вікно може змінити hotlist (R-373).
        let Some(target) = mc_config::hotlist::mark_of(group(&shell.hotlist, &path), index) else {
            return DialogKey::Taken;
        };
        let removal = Removal { op: Op::Remove { group: mc_config::hotlist::labels_of(&shell.hotlist, &path), target }, label, non_empty };
        match text {
            // Запитання лягає поверх діалогу hotlist.
            Some(text) => cx.after(move |shell, _, cx| shell.hotlist_remove_ask(text, removal, confirmed_entry, ticket, cx)),
            None => cx.after(move |shell, _, cx| shell.hotlist_remove_now(removal, ticket, cx)),
        }
        DialogKey::Taken
    }

    /// `init_movelist`: переміщення починається в поточній групі.
    fn start_move(&mut self, nodes: &[Node]) {
        let Some(Row::Child(index)) = self.view.row(nodes) else {
            return;
        };
        let from = self.view.path.clone();
        let label = group(nodes, &from)[index].label().to_string();
        self.moving = Some(MoveState { from: from.clone(), index, label, view: ListView { path: from, current: 0, top: 0 } });
    }

    /// Кінець переміщення (`B_MOVE` у `hotlist_run_cmd`): після або перед
    /// рядком, на якому стоїть список переміщення.
    fn finish_move(&mut self, place: Place, cx: &mut DialogCx) -> DialogKey {
        let Some(moving) = self.moving.take() else {
            return DialogKey::Taken;
        };
        let nodes = &cx.shell.hotlist;
        // Група, яку показує діалог, — назвами: вставка перед нею зсуває
        // індекси (codeReview261006 WGF #73).
        let shown = mc_config::hotlist::labels_of(nodes, &self.view.path);
        let target = moving.view.path.clone();
        let at = moving.view.row(nodes);
        // Той самий рядок — нічого не міняється; у себе групу не кладемо.
        if at == Some(Row::Child(moving.index)) && target == moving.from {
            return DialogKey::Taken;
        }
        let mut item_path = moving.from.clone();
        item_path.push(moving.index);
        if target.starts_with(&item_path) {
            return DialogKey::Taken;
        }
        let Some(node) = mc_config::hotlist::mark_of(group(nodes, &moving.from), moving.index) else {
            return DialogKey::Taken;
        };
        let dest = group(nodes, &target);
        let at = match (at, place) {
            (Some(Row::Child(i)), Place::After) => mc_config::hotlist::mark_of(dest, i).map_or(Anchor::End, Anchor::After),
            (Some(Row::Child(i)), _) => mc_config::hotlist::mark_of(dest, i).map_or(Anchor::End, Anchor::Before),
            (Some(Row::DotDot), _) => Anchor::Start,
            (None, _) => Anchor::End,
        };
        let op = Op::Move {
            from: mc_config::hotlist::labels_of(nodes, &moving.from),
            target: node,
            to: mc_config::hotlist::labels_of(nodes, &target),
            at,
        };
        let ticket = cx.ticket;
        cx.after(move |shell, _, cx| {
            shell.hotlist_change(op, cx);
            let path = mc_config::hotlist::path_of_labels(&shell.hotlist, &shown).unwrap_or_default();
            // `listbox_remove_list` + `fill_listbox`: список заново, з початку.
            shell.modals.with::<HotlistDialog, _>(ticket, |dialog| dialog.view = ListView { path, current: 0, top: 0 });
            cx.notify();
        });
        DialogKey::Taken
    }
}

impl Dialog for HotlistDialog {
    /// Розділ keymap — лише там, де його команда діє: список переміщення й
    /// список з'єднань — просто діалог.
    fn context(&self) -> &'static str {
        if self.moving.is_some() || self.vfs.is_some() { "dialog" } else { "hotlist" }
    }

    /// Кнопки режиму; список фокуса не бере (I-11.11a), тож Tab і стрілки
    /// вліво-вправо ходять лише по кнопках, а Enter натискає виділену. Cancel
    /// головного списку — скасування; у списку переміщення він лише повертає
    /// до hotlist (`init_movelist` — окремий діалог MC), як і Esc.
    fn widgets(&self) -> Vec<Widget> {
        let moving = self.moving.is_some();
        let mut widgets = Vec::new();
        widgets.extend(self.buttons().iter().map(|(_, label, default)| {
            let button = Widget::button(button_id(label), *label);
            if *default {
                button.default()
            } else if *label == "&Cancel" && !moving {
                button.cancel()
            } else {
                button.stays()
            }
        }));
        widgets
    }

    fn escape(&mut self) -> Escape {
        // Зі списку переміщення — назад у hotlist, виділення — на «Change
        // to», як після будь-якої дії (I-11.11a).
        if self.moving.take().is_some() { Escape::Back(Some(change_to())) } else { Escape::Close }
    }

    /// Кнопка — Enter на виділеній, гаряча літера чи клік; після дії
    /// виділення вертається на «Change to» (I-11.11a).
    fn pressed(&mut self, id: WidgetId, cx: &mut DialogCx) -> DialogKey {
        let Some((_, label, _)) = self.buttons().iter().find(|(_, label, _)| button_id(label) == id) else {
            return DialogKey::Pass;
        };
        let result = self.button(label, cx);
        cx.set_focus(change_to());
        result
    }

    /// Клавіші списку (`hotlist_handle_key`) — за будь-якої виділеної кнопки:
    /// вгору-вниз по рядках; вліво-вправо — базі, по кнопках (I-11.11a);
    /// літери — гарячі, базі.
    fn key(&mut self, keystroke: &gpui::Keystroke, cx: &mut DialogCx) -> DialogKey {
        let shell: &McShell = cx.shell;
        let lines = self.lines(cx.rows);
        let key = keystroke.key.as_str();
        if self.vfs.is_some() {
            return match key {
                "up" | "down" | "pageup" | "pagedown" | "home" | "end" => self.vfs_key(key, lines),
                _ => DialogKey::Pass,
            };
        }
        let alt = keystroke.modifiers.alt;
        let moving = self.moving.is_some();
        let view = self.view_mut();
        let len = rows(&shell.hotlist, &view.path).len();
        match key {
            "up" => view.current = if view.current == 0 { len.saturating_sub(1) } else { view.current - 1 },
            "down" => view.current = if view.current + 1 >= len { 0 } else { view.current + 1 },
            "pageup" => view.current = view.current.saturating_sub(lines.saturating_sub(1)),
            "pagedown" => view.current += lines.saturating_sub(1),
            "home" => view.current = 0,
            "end" => view.current = len.saturating_sub(1),
            "enter" if alt && !moving => {
                // Alt-Enter: `cd каталог` у командний рядок.
                if let Some(Row::Child(i)) = view.row(&shell.hotlist)
                    && let Some(Node::Entry { directory, .. }) = group(&shell.hotlist, &view.path).get(i)
                {
                    // `hotlist.c:541`: `input_insert` без екранування — інакше
                    // `cd` злилося б з каталогом в одне слово. Слово — з форми
                    // запису: `~/` лишається, щоб bash розгорнув тильду (R-05).
                    let word = mc_vfs::Tilde::parse(directory).map_or_else(|| mc_ext::macros::name_quote(directory), |tilde| tilde.shell_word());
                    let command = format!("cd {word}");
                    cx.after(move |shell, _, _| shell.prompt.line_mut().insert(&command));
                    return DialogKey::Done;
                }
            }
            _ => return DialogKey::Pass,
        }
        let view = self.view_mut();
        let len = rows(&shell.hotlist, &view.path).len();
        view.clamp(len, lines);
        DialogKey::Taken
    }

    /// `Delete` — кнопка Remove над рядком; під «Moving …» і в списку
    /// з'єднань прибирати нічого.
    fn action(&mut self, action: &dyn gpui::Action, cx: &mut DialogCx) -> DialogKey {
        if !action.as_any().is::<Delete>() || self.moving.is_some() || self.vfs.is_some() {
            return DialogKey::Pass;
        }
        cx.set_focus(change_to());
        self.remove(cx)
    }

    /// Рядок мишею (`listbox_mouse_callback`): вибрати; подвійний клік —
    /// дія списку, як Enter.
    fn click_row(&mut self, index: usize, clicks: usize, cx: &mut DialogCx) -> DialogKey {
        self.view_mut().current = index;
        if clicks < 2 {
            return DialogKey::Taken;
        }
        cx.set_focus(change_to());
        self.enter(cx)
    }

    /// Колесо — рядок угору чи вниз, без переходу з кінця на початок.
    fn wheel(&mut self, _: usize, up: bool, cx: &mut DialogCx) -> DialogKey {
        let len = self.texts(&cx.shell.hotlist).len();
        let lines = self.lines(cx.rows);
        let view = self.view_mut();
        if up {
            view.current = view.current.saturating_sub(1);
        } else if view.current + 1 < len {
            view.current += 1;
        }
        view.clamp(len, lines);
        DialogKey::Taken
    }

    /// Тіло діалогу (`init_hotlist` / `init_movelist`): рамка групи зі
    /// списком, під нею (лише в головному) рамка «Directory path», лінія і два
    /// рядки кнопок. Під «Moving …» видно сам hotlist (`init_movelist` —
    /// другий діалог): на шарі під верхнім — він же без «Moving».
    fn render(&self, rcx: &RenderCx) -> crate::dialog::DialogView {
        if rcx.layer == crate::modal::Layer::Under && self.moving.is_some() {
            let hotlist = HotlistDialog { view: self.view.clone(), moving: None, vfs: None };
            let under = RenderCx { shell: rcx.shell, columns: rcx.columns, rows: rcx.rows, layer: rcx.layer, ticket: rcx.ticket, widgets: hotlist.widgets(), base: Default::default() };
            return hotlist.render(&under);
        }
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let nodes = &rcx.shell.hotlist;
        let width = self.width(rcx.columns).min(rcx.columns.saturating_sub(6)).max(20);
        let moving = self.moving.is_some();
        let vfs = self.vfs.as_ref();
        let view = self.moving.as_ref().map_or(&self.view, |mv| &mv.view);
        let lines = self.lines(rcx.rows);
        let list_cols = width.saturating_sub(2);
        let texts = self.texts(nodes);
        // Список завжди діє — його курсор завжди в кольорі фокуса списку.
        let list = mc_widget::listbox_rows(&texts, view.top, view.current, lines, list_cols, theme.dialog, theme.listbox_focus, m);
        // `update_path_name`: назва поточної групи в рамці, обрізана до
        // ширини списку, і шлях вибраного рядка під нею.
        let label = match vfs {
            Some(_) => "Top level group".to_string(),
            None => group_label(nodes, &view.path),
        };
        let title = mc_text::truncate_middle(&label, list_cols.saturating_sub(2));
        let marks = mc_widget::listbox_scroll_marks(texts.len(), view.top, view.current, lines);
        let mut group_box = div().relative().child(mc_widget::groupbox(&title, width, theme.dialog, theme.dialog, m, list));
        for (i, mark) in marks.iter().enumerate() {
            if let Some(mark) = mark {
                group_box = group_box.child(div().absolute().left(m.width_of(width - 1)).top(m.line_height * (i + 1) as f32).child(rcx.text(mark.to_string(), theme.dialog, None)));
            }
        }
        let mut body = div().flex().flex_col().child(rcx.wheel(group_box, 0));
        if !moving {
            let path = match vfs {
                Some(paths) => paths.get(view.current).cloned().unwrap_or_default(),
                None => match view.row(nodes) {
                    Some(Row::DotDot) => "..".to_string(),
                    Some(Row::Child(i)) => match group(nodes, &view.path).get(i) {
                        Some(Node::Entry { directory, .. }) => directory.clone(),
                        Some(Node::Group { .. }) => "Subgroup - press ENTER to see list".into(),
                        _ => String::new(),
                    },
                    None => String::new(),
                },
            };
            let label = pad_right(&mc_text::truncate_middle(&path, list_cols), width.saturating_sub(2));
            body = body.child(mc_widget::groupbox(
                "Directory path",
                width,
                theme.dialog,
                theme.dialog,
                m,
                div().flex().child(div().flex_none().w(m.cell_width)).child(rcx.text(label, theme.dialog, None)).into_any_element(),
            ));
        }
        let buttons = self.buttons();
        let (_, arranged) = arrange(buttons, width + 6);
        body = body.child(separator(width, theme.dialog, m));
        for row in 0..buttons.iter().map(|b| b.0 + 1).max().unwrap_or(1) {
            let mut line = div().relative().flex_none().h(m.line_height).w(m.width_of(width));
            for (i, button) in arranged.iter().enumerate().filter(|(_, b)| b.row == row) {
                line = line.child(div().absolute().left(m.width_of(button.x)).child(rcx.button(button_id(buttons[i].1), &theme)));
            }
            body = body.child(line);
        }
        crate::dialog::DialogView::new(self.title(), width, body.into_any_element()).at(crate::dialog::Place::Center).keyed(lines)
    }

    fn finish(self: Box<Self>, _: DialogEnd, _: &mut McShell, _: &mut Window, _: &mut Context<McShell>) {}

    crate::dialog::dialog_any!();
}

/// Піддіалог введення hotlist: «Add to hotlist», «New hotlist entry», «New
/// hotlist group».
pub(crate) struct HotlistInputDialog {
    kind: HotlistInputKind,
    title: &'static str,
    prompt: String,
    first: Input,
    /// Друге поле — шлях нового запису.
    second: Option<Input>,
    /// Куди вставити; `None` — Cancel.
    place: Place,
    /// Каталог, названий у питанні «Add to hotlist»: додається він, а не
    /// той, де панель стоїть у мить відповіді.
    current: String,
}

/// Віджети піддіалогу: поля з нуля, кнопки з `HI_BUTTON` — Append,
/// Insert, Cancel; «Add to hotlist» — поле, OK і Cancel (`input_dialog`).
const HI_BUTTON: WidgetId = 2;

impl Dialog for HotlistInputDialog {
    fn widgets(&self) -> Vec<Widget> {
        if self.kind == HotlistInputKind::AddCurrent {
            return crate::input_dialog::field_widgets();
        }
        let mut widgets = vec![Widget::field(0)];
        if self.second.is_some() {
            widgets.push(Widget::field(1));
        }
        widgets.extend([Widget::button(HI_BUTTON, "&Append"), Widget::button(HI_BUTTON + 1, "&Insert"), Widget::button(HI_BUTTON + 2, "&Cancel").cancel()]);
        widgets
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        match id {
            0 => Some(&mut self.first),
            1 => self.second.as_mut(),
            _ => None,
        }
    }

    /// Enter у полі — «Append» (`B_ENTER` у `add_new_entry_cmd`): місце й
    /// так `After`; Insert — перед вибраним.
    fn pressed(&mut self, id: WidgetId, _: &mut DialogCx) -> DialogKey {
        if self.kind != HotlistInputKind::AddCurrent && id == HI_BUTTON + 1 {
            self.place = Place::Before;
        }
        DialogKey::Pass
    }

    fn fields(&self) -> Vec<&Input> {
        std::iter::once(&self.first).chain(self.second.as_ref()).collect()
    }

    fn render(&self, rcx: &RenderCx) -> crate::dialog::DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        // «Add to hotlist» — `input_dialog` (`COLS / 2`), решта — 64.
        let width = match self.kind {
            HotlistInputKind::AddCurrent => crate::modal::input_dialog_width(&self.prompt, rcx.columns),
            _ => 64 - 6,
        }
        .min(rcx.columns.saturating_sub(6))
        .max(20);
        let body = if self.kind == HotlistInputKind::AddCurrent {
            crate::input_dialog::field_body(rcx, &self.prompt, &self.first, width, &theme)
        } else {
            // `add_new_entry_input` / `add_new_group_input`: підписи над
            // полями, лінія і Append / Insert / Cancel.
            let mut body = div().flex().flex_col().child(rcx.text(pad_right(&self.prompt, width), theme.dialog, Some(width))).child(rcx.field(0, &self.first, width, &theme));
            if let Some(second) = &self.second {
                body = body
                    .child(rcx.text(" ".repeat(width), theme.dialog, Some(width)))
                    .child(rcx.text(pad_right("Directory path:", width), theme.dialog, Some(width)))
                    .child(rcx.field(1, second, width, &theme));
            }
            body.child(separator(width, theme.dialog, m))
                .child(rcx.button_row(&[HI_BUTTON, HI_BUTTON + 1, HI_BUTTON + 2], width, &theme))
                .into_any_element()
        };
        crate::dialog::DialogView::new(self.title, width, body)
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        if end == DialogEnd::Done {
            let second = self.second.map(|s| s.value().to_string());
            shell.answer_hotlist_input(self.kind, self.first.value().to_string(), second, self.place, self.current.clone(), cx);
        }
    }

    crate::dialog::dialog_any!();
}

impl McShell {
    /// `vfs_list` (Ctl-x a): архіви, чиї індекси тримає Opsbox, і сервери
    /// SFTP, до яких він підключений (B-045).
    pub(crate) fn vfs_list(&mut self, _: &VfsList, _w: &mut Window, cx: &mut Context<Self>) {
        self.vfs_list_refresh(false, cx);
    }

    /// Список VFS — наново; `free` — спершу «Free VFSs now»: Opsbox забуває
    /// все, чого не тримає жоден живий об'єкт сесій — каталог панелі,
    /// вузол, файл переглядача, пункт списку (PT-6.22).
    fn vfs_list_refresh(&mut self, free: bool, cx: &mut Context<Self>) {
        // Відповідь — у той самий список VFS (його квиток), а не в те, що
        // згори в мить приходу; списку ще нема — новий.
        let list = self.modals.top_ticket().filter(|_| self.modals.top_as::<HotlistDialog>().is_some_and(|dialog| dialog.vfs.is_some()));
        let work = move |host: mc_session::Session| async move {
            if free {
                host.vfs().free().await;
            }
            host.vfs().active().await
        };
        self.call(self.link_target(), crate::call::Call::action().context("Cannot list active VFS"), work, move |this, paths, _| match list {
            Some(ticket) => {
                this.modals.with::<HotlistDialog, _>(ticket, |dialog| {
                    dialog.view.current = dialog.view.current.min(paths.len().saturating_sub(1));
                    dialog.vfs = Some(paths);
                });
            }
            None => {
                this.show_dialog(HotlistDialog { vfs: Some(paths), ..Default::default() });
            }
        }, cx);
    }

    /// `hotlist_cmd`: Ctl-\ відкриває діалог.
    pub(crate) fn hotlist(&mut self, _: &HotList, _w: &mut Window, cx: &mut Context<Self>) {
        if self.no_valise("Hotlist", "the hotlist lives", cx) {
            return;
        }
        self.show_dialog(HotlistDialog::default());
        cx.notify();
    }

    /// Одна зміна hotlist (SPEC pult-opsbox P-12.2): тут — одразу, у валізі
    /// — поверх того, що в ній зараз лежить, щоб зміна з сесії іншого
    /// табору не загубилась. Файл, що розібрався з помилкою, не пишеться.
    fn hotlist_change(&mut self, op: Op, cx: &mut Context<Self>) {
        // Зламаний файл не пишеться — людина знає, чому дія не лягла (R-66).
        if self.hotlist_readonly {
            self.modals.error("The hotlist file has errors and is not changed: fix it in the valise first");
            cx.notify();
            return;
        }
        if !mc_config::hotlist::apply(&mut self.hotlist, &op) {
            return;
        }
        self.save_hotlist_op(op, cx);
    }

    /// Ctl-x h (`add2hotlist_cmd`) — запитує назву і дописує в кінець.
    pub(crate) fn hotlist_add(&mut self, _: &HotListAdd, window: &mut Window, cx: &mut Context<Self>) {
        if self.no_valise("Hotlist", "the hotlist lives", cx) {
            return;
        }
        self.open_hotlist_input(HotlistInputKind::AddCurrent, window);
        cx.notify();
    }

    fn open_hotlist_input(&mut self, kind: HotlistInputKind, window: &Window) {
        // Домівка — `~`, як у заголовку панелі: валіза їздить між таборами,
        // і запис `~/…` веде в домівку того хоста, де табір (DR-447).
        // Каталог запису — оборотною формою з тильдою (PF-2.4), підписи —
        // показом.
        let tilde = self.host_facts().tilde(&self.list(self.active).cwd);
        let (cwd, stored) = (tilde.display(), tilde.stored().into_string());
        let columns = self.metrics.columns_in(window.viewport_size().width);
        let (title, prompt, first, second) = match kind {
            HotlistInputKind::AddCurrent => {
                let format = "Label for \"%s\":";
                let room = columns.saturating_sub(2 * UX + mc_text::display_width(format) + 8);
                ("Add to hotlist", format!("Label for \"{}\":", mc_text::truncate_middle(&cwd, room)), cwd.clone(), None)
            }
            HotlistInputKind::NewEntry => ("New hotlist entry", "Directory label:".to_string(), cwd.clone(), Some(stored.clone())),
            HotlistInputKind::NewGroup => ("New hotlist group", "Name of new group:".to_string(), String::new(), None),
        };
        // Піддіалог лягає поверх діалогу hotlist; той повертається, щойно
        // піддіалог знімуть.
        let dialog = HotlistInputDialog {
            kind,
            title,
            prompt,
            // Історії MC: «Add to hotlist» — `mc.hotlist.add`, нові запис і
            // група — `input-lbl` і `input` (`hotlist.c:997`, `:1062`).
            first: self.history_input(
                first,
                58,
                match kind {
                    HotlistInputKind::AddCurrent => "mc.hotlist.add",
                    HotlistInputKind::NewEntry => "input-lbl",
                    HotlistInputKind::NewGroup => "input",
                },
            ),
            second: second.map(|s| self.history_input(s, 58, "input-lbl")),
            place: Place::After,
            current: stored,
        };
        self.show_dialog(dialog);
    }

    /// Відповідь піддіалогу введення: новий вузол на місце `place`.
    fn answer_hotlist_input(&mut self, kind: HotlistInputKind, first: String, second: Option<String>, place: Place, cwd: String, cx: &mut Context<Self>) {
        let node = match kind {
            HotlistInputKind::AddCurrent if !first.is_empty() => Node::Entry { label: first, directory: cwd },
            HotlistInputKind::NewEntry if !first.is_empty() && second.as_deref().is_some_and(|s| !s.is_empty()) => {
                Node::Entry { label: first, directory: second.unwrap_or_default() }
            }
            HotlistInputKind::NewGroup if !first.is_empty() => Node::Group { label: first, children: Vec::new() },
            _ => {
                cx.notify();
                return;
            }
        };
        self.hotlist_insert(node, place, cx);
        cx.notify();
    }

    /// `add2hotlist`: після поточного, перед ним або в кінець групи; `..`
    /// лишається першим.
    fn hotlist_insert(&mut self, node: Node, place: Place, cx: &mut Context<Self>) {
        // Поза діалогом (Ctl-x h) — у кінець верхньої групи.
        let (view, current) = match self.modals.top_as::<HotlistDialog>() {
            Some(dialog) => (dialog.view.clone(), dialog.view.row(&self.hotlist)),
            None => (ListView::default(), None),
        };
        let children = group(&self.hotlist, &view.path);
        let at = match (place, current) {
            (_, Some(Row::DotDot)) => Anchor::Start,
            (Place::After, Some(Row::Child(i))) => mc_config::hotlist::mark_of(children, i).map_or(Anchor::End, Anchor::After),
            (Place::Before, Some(Row::Child(i))) => mc_config::hotlist::mark_of(children, i).map_or(Anchor::End, Anchor::Before),
            _ => Anchor::End,
        };
        let group = mc_config::hotlist::labels_of(&self.hotlist, &view.path);
        self.hotlist_change(Op::Insert { group, at, node }, cx);
    }

    /// Перехід панеллю в каталог запису (PF-2.4): `~` — домівка хоста табору
    /// (DR-447); домівки ще не знаємо — «Cannot change directory to», а не
    /// каталог `~` (R-266).
    fn hotlist_cd(&mut self, directory: &str, cx: &mut Context<Self>) {
        let path = mc_vfs::Tilde::parse(directory).and_then(|tilde| self.host_facts().untilde(&tilde));
        self.cd_place(path, directory, cx);
    }

    /// Перехід у каталог зі списку VFS (архів, сервер): адреса як є.
    fn vfs_cd(&mut self, directory: &str, cx: &mut Context<Self>) {
        self.cd_place(mc_vfs::VfsPath::parse(directory), directory, cx);
    }

    /// Запитання про видалення поверх діалогу hotlist `hotlist`.
    fn hotlist_remove_ask(&mut self, text: String, removal: Removal, confirmed_entry: bool, hotlist: Ticket, cx: &mut Context<Self>) {
        // Питання про запис з `safe_delete` — фокус на No, як F8
        // (`hotlist.c:1148`, R-153); про непорожню групу — на Yes, як MC.
        let focus = usize::from(confirmed_entry && self.conf.config().options.safe_delete);
        self.show_dialog(crate::query::QueryDialog::new("Delete", text, &["&Yes", "&No"], focus, true, move |this, answer, _, cx| {
            this.answer_hotlist_remove(answer == Some(0), removal, confirmed_entry, hotlist, cx);
        }));
        cx.notify();
    }

    /// Відповідь на запитання про видалення.
    fn answer_hotlist_remove(&mut self, yes: bool, removal: Removal, confirmed_entry: bool, hotlist: Ticket, cx: &mut Context<Self>) {
        if !yes {
            return;
        }
        // Після «видалити запис?» непорожня група питає ще раз.
        if confirmed_entry && removal.non_empty {
            let text = format!("Group \"{}\" is not empty.\nRemove it?", removal.label);
            self.hotlist_remove_ask(text, removal, false, hotlist, cx);
            return;
        }
        self.hotlist_remove_now(removal, hotlist, cx);
    }

    fn hotlist_remove_now(&mut self, removal: Removal, hotlist: Ticket, cx: &mut Context<Self>) {
        self.hotlist_change(removal.op, cx);
        // `listbox_remove_current`: курсор лишається на місці, але в межах.
        let nodes = &self.hotlist;
        self.modals.with::<HotlistDialog, _>(hotlist, |dialog| {
            let len = rows(nodes, &dialog.view.path).len();
            dialog.view.current = dialog.view.current.min(len.saturating_sub(1));
        });
        cx.notify();
    }
}

/// Піддіалоги введення hotlist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HotlistInputKind {
    /// `add2hotlist_cmd`: «Add to hotlist», назва поточного каталогу.
    AddCurrent,
    /// `add_new_entry_input`: назва і шлях, Append / Insert / Cancel.
    NewEntry,
    /// `add_new_group_input`: назва групи, Append / Insert / Cancel.
    NewGroup,
}

/// Видалення з hotlist, вирішене в мить питання: операція над названим
/// вузлом, його підпис і чи це непорожня група (R-373).
struct Removal {
    op: Op,
    label: String,
    non_empty: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DB-3.1: Esc у списку переміщення повертає до hotlist (`init_movelist`
    /// — окремий діалог MC), наступний закриває його.
    #[test]
    fn esc_з_moving_повертає_до_hotlist() {
        let mut dialog = HotlistDialog {
            moving: Some(MoveState { from: Vec::new(), index: 0, label: "x".into(), view: ListView::default() }),
            ..Default::default()
        };
        assert_eq!(dialog.escape(), Escape::Back(Some(change_to())));
        assert!(dialog.moving.is_none());
        assert_eq!(dialog.escape(), Escape::Close);
    }

    #[test]
    fn кнопки_як_у_init_i18n_stuff() {
        let (cols, buttons) = arrange(&HOTLIST_BUTTONS, 114);
        assert_eq!(cols, 114);
        let xs: Vec<(usize, usize)> = buttons.iter().map(|b| (b.row, b.x)).collect();
        assert_eq!(
            xs,
            vec![(0, 0), (0, 16), (0, 32), (0, 114 - 10 - 6), (1, 0), (1, 14), (1, 28), (1, 39)]
        );
    }

    #[test]
    fn рядки_групи() {
        let nodes = vec![
            Node::Group {
                label: "g".into(),
                children: vec![Node::Entry {
                    label: "e".into(),
                    directory: "/e".into(),
                }],
            },
            Node::Comment("c".into()),
            Node::Entry {
                label: "tmp".into(),
                directory: "/tmp".into(),
            },
        ];
        let top: Vec<String> = rows(&nodes, &[]).into_iter().map(|(_, t)| t).collect();
        assert_eq!(top, ["->g", "tmp"]);
        let inner: Vec<String> = rows(&nodes, &[0]).into_iter().map(|(_, t)| t).collect();
        assert_eq!(inner, ["..", "e"]);
    }
}
