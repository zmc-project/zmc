//! Фонові завдання (`background.c`, `jobs_box`): копіювання чи
//! переміщення з кнопкою «Background» іде без вікна прогресу, а список
//! «Background jobs» зупиняє, продовжує й знімає їх.

use super::*;

/// Рядків на сторінку списку завдань (PgUp, PgDn).
const JOBS_PAGE: usize = 8;
use crate::dialog::DialogKey;
use crate::dialog_base::{Widget, WidgetId};

/// Віджети `jobs_box`: список і кнопки `&Stop`, `&Resume`, `&Kill` (діють і
/// лишають діалог), `&OK` — типова й скасування (`boxes.c:1214`).
const J_LIST: WidgetId = 0;
const J_STOP: WidgetId = 1;
const J_RESUME: WidgetId = 2;
const J_KILL: WidgetId = 3;
const J_OK: WidgetId = 4;
/// `lines = 15`, список — `lines - 6` рядків.
const LIST_ROWS: usize = 9;
/// `cols = MAX (60, кнопки + 6)`.
pub(crate) const COLS: usize = 60;

/// Діалог «Background jobs». Вибір — завдання (ключ операції), яке людина
/// бачила, а не номер рядка: скінчене завдання зникає зі списку, і номер
/// означав би вже інше (R-573).
pub(crate) struct JobsDialog {
    selected: Option<u64>,
}

impl JobsDialog {
    /// Рядок вибраного завдання; його вже нема — перший.
    fn row(&self, shell: &McShell) -> usize {
        self.selected.and_then(|key| shell.session.background_ops().position(|op| op.key == key)).unwrap_or(0)
    }

    /// Вибрати завдання рядка `row`.
    fn select(&mut self, shell: &McShell, row: usize) {
        self.selected = shell.session.background_ops().nth(row).map(|op| op.key);
    }
}

impl McShell {
    /// Ctl-x j (`CK_Jobs`).
    pub(crate) fn jobs_box(&mut self, _: &Jobs, _w: &mut Window, cx: &mut Context<Self>) {
        let selected = self.session.background_ops().next().map(|op| op.key);
        self.show_dialog(JobsDialog { selected });
        cx.notify();
    }

    /// `task_cb`: Stop / Resume / Kill над завданням `key` — фоновою
    /// операцією (EN-10.1); скінчилось — нічого.
    fn task_cb(&mut self, key: u64, button: usize, cx: &mut Context<Self>) {
        if !self.session.background_ops().any(|op| op.key == key) {
            return;
        }
        match button {
            0 | 1 => {
                if let Some(op) = self.session.op_mut(key) {
                    op.state.suspended = button == 0;
                    op.state.cancel.set_suspended(button == 0);
                }
            }
            // Kill: операція — й її питання (EN-10.1); кінець прибере її сам.
            _ => self.kill_operation(key, cx),
        }
    }
}

impl crate::dialog::Dialog for JobsDialog {
    fn context(&self) -> &'static str {
        "jobs"
    }

    fn widgets(&self) -> Vec<Widget> {
        vec![
            Widget::list(J_LIST),
            Widget::button(J_STOP, "&Stop").stays(),
            Widget::button(J_RESUME, "&Resume").stays(),
            Widget::button(J_KILL, "&Kill").stays(),
            Widget::button(J_OK, "&OK").default().cancel(),
        ]
    }

    /// Клавіші списку — лише з фокусом на ньому (база, `list_key`).
    fn list_key(&mut self, _: WidgetId, keystroke: &gpui::Keystroke, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        let count = cx.shell.session.background_ops().count();
        match crate::dialog_base::list_motion(&keystroke.key, self.row(cx.shell), count, JOBS_PAGE, false) {
            Some(row) => {
                self.select(cx.shell, row);
                DialogKey::Taken
            }
            None => DialogKey::Pass,
        }
    }

    /// `task_cb`: Stop / Resume / Kill над вибраним завданням.
    fn pressed(&mut self, id: WidgetId, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        if id == J_OK {
            return DialogKey::Pass;
        }
        let Some(key) = self.selected else { return DialogKey::Pass };
        let button = id - J_STOP;
        cx.after(move |shell, _, cx| shell.task_cb(key, button, cx));
        // Kill прибирає рядок: вибір — на сусідньому в списку.
        if id == J_KILL {
            let row = self.row(cx.shell);
            let count = cx.shell.session.background_ops().count();
            self.select(cx.shell, if row + 1 < count { row + 1 } else { row.saturating_sub(1) });
        }
        DialogKey::Pass
    }

    /// Рядок списку мишею: фокус на списку і вибір рядка.
    fn click_row(&mut self, index: usize, _: usize, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        cx.set_focus(J_LIST);
        if index < cx.shell.session.background_ops().count() {
            self.select(cx.shell, index);
        }
        DialogKey::Taken
    }

    /// Колесо: стрілки тут і так не переходять з кінця на початок.
    fn wheel(&mut self, _: usize, up: bool, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        cx.set_focus(J_LIST);
        let count = cx.shell.session.background_ops().count();
        let row = self.row(cx.shell);
        self.select(cx.shell, if up { row.saturating_sub(1) } else { (row + 1).min(count.saturating_sub(1)) });
        DialogKey::Taken
    }

    /// Список `Running|Stopped інфо` на всю ширину від колонки 2, лінія,
    /// кнопки по центру.
    fn render(&self, rcx: &crate::dialog::RenderCx) -> crate::dialog::DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let width = (COLS - 6).min(rcx.columns.saturating_sub(6)).max(20);
        let items: Vec<String> = rcx.shell.session.background_ops().map(|op| format!("{} {}", if op.state.suspended { "Stopped" } else { "Running" }, op.label)).collect();
        // `listbox_new (2, 2, lines - 6, cols - 6)`: на колонку лівіше за вміст.
        let list = mc_widget::listbox_rows(&items, 0, self.row(rcx.shell), LIST_ROWS, COLS - 6 + 2, theme.dialog, if rcx.focused(J_LIST) { theme.listbox_focus } else { theme.dialog_focus }, m);
        let body = div()
            .flex()
            .flex_col()
            .child(rcx.wheel(div().ml(-m.cell_width).child(list), 0))
            .child(mc_widget::separator(width, theme.dialog, m))
            .child(rcx.button_row(&[J_STOP, J_RESUME, J_KILL, J_OK], width, &theme))
            .into_any_element();
        crate::dialog::DialogView::new("Background jobs", width, body).at(crate::dialog::Place::Center)
    }

    /// Список закрито — питання фонових операцій, що чекали вільного екрана.
    fn finish(self: Box<Self>, _: crate::dialog::DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        shell.show_waiting_asks(cx);
    }

    crate::dialog::dialog_any!();
}
