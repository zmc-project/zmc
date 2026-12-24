//! «External panelize» (`panelize.c`): вивід команди — список панелі.

use super::*;
use std::os::unix::ffi::OsStrExt as _;
use crate::dialog::DialogKey;
use crate::dialog_base::{Widget, WidgetId};

/// Кнопки `panelize_but`.
const BUTTONS: [&str; 4] = ["Pane&lize", "&Remove", "&Add new", "&Cancel"];
/// Віджети: список, поле команди, кнопки `BUTTONS` з `P_BUTTON`.
const P_LIST: WidgetId = 0;
const P_COMMAND: WidgetId = 1;
const P_BUTTON: WidgetId = 2;
/// Рядків списку в рамці (`listbox_new (…, 10, …)`).
const LIST_ROWS: usize = 10;
/// Пункт, якого не можна видалити.
const OTHER: &str = "Other command";

pub(crate) struct PanelizeDialog {
    /// Мітка й команда, за міткою (`panelize_entry_cmp_by_label`).
    entries: Vec<(String, String)>,
    selected: usize,
    top: usize,
    pub(crate) input: Input,
    /// Натиснута кнопка (`panelize_but`).
    button: usize,
}

impl PanelizeDialog {
    /// `update_command`: поле — команда вибраного пункту.
    fn select(&mut self, index: usize) {
        self.selected = index.min(self.entries.len().saturating_sub(1));
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + LIST_ROWS {
            self.top = self.selected + 1 - LIST_ROWS;
        }
        let command = self.entries[self.selected].1.clone();
        self.input.set_value(command);
    }
}

/// Ширина ряду кнопок за `external_panelize_init`: `str_term_width1` рахує
/// і `&`.
fn blen() -> usize {
    BUTTONS.len() - 1
        + BUTTONS
            .iter()
            .enumerate()
            .map(|(i, l)| l.chars().count() + 4 + if i == 0 { 2 } else { 0 })
            .sum::<usize>()
}

/// Ширина діалогу: `MAX (COLS - 6, blen + 4)`.
pub(crate) fn dialog_cols(columns: usize) -> usize {
    columns.saturating_sub(6).max(blen() + 4)
}

impl McShell {
    /// Ctl-x ! (`external_panelize_cmd`).
    pub(crate) fn external_panelize(&mut self, _: &ExternalPanelize, _w: &mut Window, cx: &mut Context<Self>) {
        // `panelize.c:440`: на архіві й на сервері команда виконалась би
        // тут, у каталозі, з якого підключались.
        if self.list(self.active).local_cwd().is_none() {
            self.modals.error("Cannot run external panelize in a non-local directory");
            cx.notify();
            return;
        }
        let mut entries = self.conf.config().panelize.clone();
        entries.push((OTHER.into(), String::new()));
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let selected = entries.iter().position(|e| e.0 == OTHER).unwrap_or(0);
        let mut dialog = PanelizeDialog {
            entries,
            selected: 0,
            top: 0,
            input: self.history_input("", 200, "in"),
            button: 3,
        };
        dialog.select(selected);
        self.show_dialog(dialog);
        cx.notify();
    }

    fn panelize_button(&mut self, dialog: PanelizeDialog, window: &mut Window, cx: &mut Context<Self>) {
        let button = dialog.button;
        let command = dialog.input.value().to_string();
        match button {
            0 if !command.trim().is_empty() => self.do_external_panelize(command, window, cx),
            // `add2panelize_cmd`: мітку питають окремо.
            2 if !command.trim().is_empty() => {
                self.modals.show(crate::input_dialog::InputDialog::new("Add to external panelize", "Enter command label:".into(), self.history_input("", 40, "mc.fm.panelize.add"), move |this, value, _, cx| {
                    this.panelize_add(value, command, cx);
                }).boxed());
            }
            _ => {}
        }
    }

    pub(crate) fn panelize_add(&mut self, label: String, command: String, cx: &mut Context<Self>) {
        if !label.is_empty() {
            self.conf_update(|config| config.panelize.push((label, command)), cx);
        }
    }

    /// `do_external_panelize`: `sh -c` у каталозі панелі, рядок виводу —
    /// ім'я; stderr — повідомленням.
    fn do_external_panelize(&mut self, command: String, _window: &mut Window, cx: &mut Context<Self>) {
        let side = self.active;
        let Some(cwd) = self.list(side).local_cwd().map(std::path::Path::to_path_buf) else {
            return;
        };
        // Команда й `lstat` кожного рядка її виводу — на хості (P-8.3).
        // Вивід команди — панелі, поки вона в тому самому каталозі; збій
        // запуску — червоним «Error» (DR-260).
        let target = self.nav_target(side);
        let dir = cwd.clone();
        self.call(target.clone(), crate::call::Call::action().context("External panelize"), move |host| host.launch().capture(&command, &dir), move |this, (stdout, stderr, _), cx| {
            // Рядок виводу — ім'я байтами (PF-4.2, R-10).
            let names = stdout.split(|b| *b == b'\n').map(|line| line.strip_suffix(b"\r").unwrap_or(line)).filter(|line| !line.is_empty()).map(|line| std::ffi::OsStr::from_bytes(line).to_os_string()).collect::<Vec<_>>();
            let err = String::from_utf8_lossy(&stderr).trim_end().to_string();
            if let Some(side) = this.target_side(&target) {
                this.panelize_in_background(side, mc_vfs::VfsPath::Local(cwd), names, cx);
            }
            if !err.is_empty() {
                this.modals.error(format!("External panelize:\n{err}"));
            }
        }, cx);
    }
}

impl crate::dialog::Dialog for PanelizeDialog {
    fn context(&self) -> &'static str {
        "panelize"
    }

    /// Remove лишає діалог: пункт зникає зі списку, як у `panelize.c`.
    fn widgets(&self) -> Vec<Widget> {
        let mut widgets = vec![Widget::list(P_LIST), Widget::field(P_COMMAND)];
        widgets.extend(BUTTONS.iter().enumerate().map(|(i, label)| {
            let button = Widget::button(P_BUTTON + i, *label);
            match i {
                0 => button.default(),
                1 => button.stays(),
                3 => button.cancel(),
                _ => button,
            }
        }));
        widgets
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        (id == P_COMMAND).then_some(&mut self.input)
    }

    /// Клавіші списку — лише з фокусом на ньому (база, `list_key`).
    fn list_key(&mut self, _: WidgetId, keystroke: &gpui::Keystroke, _: &mut crate::dialog::DialogCx) -> DialogKey {
        match crate::dialog_base::list_motion(&keystroke.key, self.selected, self.entries.len(), LIST_ROWS - 1, false) {
            Some(row) => {
                self.select(row);
                DialogKey::Taken
            }
            None => DialogKey::Pass,
        }
    }

    fn pressed(&mut self, id: WidgetId, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        self.button = id - P_BUTTON;
        // `remove_from_panelize`: «Other command» лишається.
        if self.button == 1 {
            let label = self.entries[self.selected].0.clone();
            if label != OTHER {
                self.entries.remove(self.selected);
                self.select(self.selected);
                cx.after(move |shell, _, cx| {
                    shell.conf_update(|config| config.panelize.retain(|(l, _)| *l != label), cx);
                });
            }
        }
        DialogKey::Pass
    }

    /// Рядок списку мишею: фокус на списку, вибір рядка й команда в полі;
    /// подвійний — Panelize.
    fn click_row(&mut self, index: usize, clicks: usize, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        cx.set_focus(P_LIST);
        if index < self.entries.len() {
            self.select(index);
        }
        if clicks >= 2 {
            self.button = 0;
            DialogKey::Done
        } else {
            DialogKey::Taken
        }
    }

    fn wheel(&mut self, _: usize, up: bool, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        cx.set_focus(P_LIST);
        let last = self.entries.len().saturating_sub(1);
        self.select(if up { self.selected.saturating_sub(1) } else { (self.selected + 1).min(last) });
        DialogKey::Taken
    }

    /// Поле — в історію лише на Panelize.
    fn fields(&self) -> Vec<&Input> {
        if self.button == 0 { vec![&self.input] } else { Vec::new() }
    }

    /// Рамка зі списком, «Command», поле, лінія, кнопки з `x = (cols - blen) / 2`.
    fn render(&self, rcx: &crate::dialog::RenderCx) -> crate::dialog::DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let width = (dialog_cols(rcx.columns) - 6).min(rcx.columns.saturating_sub(6)).max(20);
        let labels: Vec<String> = self.entries.iter().map(|e| e.0.clone()).collect();
        let list = mc_widget::listbox_rows(&labels, self.top, self.selected, LIST_ROWS, width - 2, theme.dialog, if rcx.focused(P_LIST) { theme.listbox_focus } else { theme.dialog_focus }, m);
        let buttons: Vec<WidgetId> = (0..BUTTONS.len()).map(|i| P_BUTTON + i).collect();
        let x = (width + 6).saturating_sub(blen()) / 2;
        let body = div()
            .flex()
            .flex_col()
            .child(rcx.wheel(mc_widget::groupbox("", width, theme.dialog, theme.dialog_title, m, list), 0))
            .child(rcx.text(pad_right("Command", width), theme.dialog, Some(width)))
            .child(rcx.field(P_COMMAND, &self.input, width, &theme))
            .child(mc_widget::separator(width, theme.dialog, m))
            .child(rcx.button_row_at(&buttons, x.saturating_sub(3), &theme))
            .into_any_element();
        crate::dialog::DialogView::new("External panelize", width, body).at(crate::dialog::Place::Center)
    }

    fn finish(self: Box<Self>, end: crate::dialog::DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        if end == crate::dialog::DialogEnd::Done {
            shell.panelize_button(*self, window, cx);
        }
    }

    crate::dialog::dialog_any!();
}
