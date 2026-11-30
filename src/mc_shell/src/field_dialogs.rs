//! Діалоги з полями вводу (bigjob entities EN-12): Make directory, Quick cd,
//! Goto переглядача, Link і Symbolic link, маска позначення й фільтра.

use super::*;
use crate::dialog::{Dialog, DialogCx, DialogEnd, DialogKey, DialogView, Place, RenderCx, dialog_any};
use crate::dialog_base::{Widget, WidgetId};
use crate::input_dialog::{CANCEL, FIELD, OK, field_body, field_widgets};
use crate::modal::input_dialog_width;
use crate::navigation::MaskKind;
use crate::operations::LinkKind;

/// `mkdir_cmd`: «Create a new Directory».
pub(crate) struct MakeDirDialog {
    pub input: Input,
}

const MKDIR_LABEL: &str = "Enter directory name:";

impl Dialog for MakeDirDialog {
    fn widgets(&self) -> Vec<Widget> {
        field_widgets()
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        (id == FIELD).then_some(&mut self.input)
    }

    fn fields(&self) -> Vec<&Input> {
        vec![&self.input]
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(false);
        let width = input_dialog_width(MKDIR_LABEL, rcx.columns).min(rcx.columns.saturating_sub(6)).max(20);
        DialogView::new("Create a new Directory", width, field_body(rcx, MKDIR_LABEL, &self.input, width, &theme))
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        let name = self.input.value().trim().to_string();
        if end != DialogEnd::Done || name.is_empty() {
            return;
        }
        // `~`, `$ЗМІННІ` і абсолютний шлях — як у MC (`cmd.c:760`), а не
        // каталог з іменем `~` (codeReview261006 #27).
        match shell.resolve_in_panel(&name, shell.active, crate::paths::Absolute::Local) {
            Ok(dir) => shell.make_dir_vfs(dir, name, cx),
            Err(bad) => {
                shell.modals.error(bad.to_string());
            }
        }
    }

    dialog_any!();
}

/// Швидкий cd (F-2.11): той самий `cd`, що в Prompt — `-` попередній
/// каталог панелі, адреса — сервер, відносний — від панелі.
pub(crate) struct CdQuickDialog {
    pub input: Input,
}

impl Dialog for CdQuickDialog {
    fn widgets(&self) -> Vec<Widget> {
        field_widgets()
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        (id == FIELD).then_some(&mut self.input)
    }

    fn fields(&self) -> Vec<&Input> {
        vec![&self.input]
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(false);
        let width = input_dialog_width("cd", rcx.columns).min(rcx.columns.saturating_sub(6)).max(20);
        DialogView::new("Quick cd", width, field_body(rcx, "cd", &self.input, width, &theme))
    }

    fn action(&mut self, action: &dyn gpui::Action, cx: &mut DialogCx) -> DialogKey {
        if action.as_any().is::<DialogNext>() && cx.focus() == Some(FIELD) {
            let text = self.input.value().to_string();
            if text.trim().is_empty() {
                return DialogKey::Pass;
            }
            let cursor = self.input.cursor();
            let ticket = cx.ticket;
            cx.after(move |shell, window, cx| {
                shell.complete_cd_field(ticket, text, cursor, window, cx);
            });
            return DialogKey::Taken;
        }
        DialogKey::Pass
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        if end == DialogEnd::Done {
            shell.cd_to(self.input.value().trim(), cx);
        }
    }

    dialog_any!();
}

/// Перехід у переглядачі (F-8.6): `123` — рядок, `0x1F` — зміщення, `50%`.
/// Кнопки OK і Cancel — як `QUICK_BUTTONS_OK_CANCEL` `mcview_dialog_goto`
/// (`mc/src/viewer/dialogs.c:171`).
pub(crate) struct GotoDialog {
    pub input: Input,
}

impl Dialog for GotoDialog {
    fn widgets(&self) -> Vec<Widget> {
        field_widgets()
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        (id == FIELD).then_some(&mut self.input)
    }

    fn fields(&self) -> Vec<&Input> {
        vec![&self.input]
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(false);
        let width = rcx.columns.min(60).min(rcx.columns.saturating_sub(6)).max(20);
        let m = rcx.metrics();
        let body = div()
            .flex()
            .flex_col()
            .gap(m.line_height / 2.)
            .child(centered_line("Line number, 0xOFFSET or PERCENT%:", width, theme.dialog, m))
            .child(rcx.field(FIELD, &self.input, 20, &theme))
            .child(div().flex().flex_col().child(separator(width, theme.dialog, m)).child(rcx.button_row(&[OK, CANCEL], width, &theme)))
            .into_any_element();
        DialogView::new("Goto", width, body)
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        if end != DialogEnd::Done || shell.active_text_viewer().is_none() {
            return;
        }
        match crate::goto::viewer(self.input.value()) {
            Some(crate::goto::Goto::Percent(value)) => shell.viewer_step(move |viewer| viewer.goto_percent(value), cx),
            Some(crate::goto::Goto::Offset(value)) => shell.viewer_step(move |viewer| viewer.goto_offset(value), cx),
            Some(crate::goto::Goto::Line(value)) => shell.viewer_goto_line(value, cx),
            Some(crate::goto::Goto::FromEnd(_)) | None => {}
        }
    }

    dialog_any!();
}

/// Створення посилання (F-3.21): жорстке — `input_expand_dialog` «Link»,
/// символьне — `symlink_box` «Symbolic link» (`boxes.c:1164`).
pub(crate) struct MakeLinkDialog {
    pub kind: LinkKind,
    /// Ім'я файлу в активній панелі.
    pub name: String,
    /// Існуючий файл, на який вкаже посилання (лише символьні).
    pub existing: Input,
    /// Ім'я нового посилання.
    pub target: Input,
}

/// Віджети Link і Symbolic link.
const LINK_EXISTING: WidgetId = 0;
const LINK_TARGET: WidgetId = 1;
const LINK_OK: WidgetId = 2;
const LINK_CANCEL: WidgetId = 3;

impl MakeLinkDialog {
    fn hard_label(&self) -> String {
        // `do_link`: `Link %s to:` з іменем, обрізаним до 46 (`str_trunc`).
        format!("Link {} to:", mc_text::truncate_middle(&self.name, 46))
    }
}

impl Dialog for MakeLinkDialog {
    /// Жорстке — одне поле нового посилання; символьне — ще й поле файла, на
    /// який воно вкаже, першим.
    fn widgets(&self) -> Vec<Widget> {
        let mut widgets = Vec::new();
        if self.kind != LinkKind::Hard {
            widgets.push(Widget::field(LINK_EXISTING));
        }
        widgets.extend([Widget::field(LINK_TARGET), Widget::button(LINK_OK, "&OK").default(), Widget::button(LINK_CANCEL, "&Cancel").cancel()]);
        widgets
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        match id {
            LINK_EXISTING => Some(&mut self.existing),
            LINK_TARGET => Some(&mut self.target),
            _ => None,
        }
    }

    fn fields(&self) -> Vec<&Input> {
        vec![&self.existing, &self.target]
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        if self.kind == LinkKind::Hard {
            let label = self.hard_label();
            let width = input_dialog_width(&label, rcx.columns).min(rcx.columns.saturating_sub(6)).max(20);
            let body = div()
                .flex()
                .flex_col()
                .child(rcx.text(pad_right(&label, width), theme.dialog, Some(width)))
                .child(rcx.field(LINK_TARGET, &self.target, width, &theme))
                .child(separator(width, theme.dialog, m))
                .child(rcx.button_row(&[LINK_OK, LINK_CANCEL], width, &theme))
                .into_any_element();
            return DialogView::new("Link", width, body);
        }
        // `symlink_box`: два поля з підписами над ними, між ними порожній
        // рядок (`QUICK_SEPARATOR (FALSE)`), лінія й OK/Cancel; `r.cols = 64`.
        let width = (64 - 6usize).min(rcx.columns.saturating_sub(6)).max(20);
        let body = div()
            .flex()
            .flex_col()
            .child(rcx.text(pad_right("Existing filename (filename symlink will point to):", width), theme.dialog, Some(width)))
            .child(rcx.field(LINK_EXISTING, &self.existing, width, &theme))
            .child(rcx.text(" ".repeat(width), theme.dialog, Some(width)))
            .child(rcx.text(pad_right("Symbolic link filename:", width), theme.dialog, Some(width)))
            .child(rcx.field(LINK_TARGET, &self.target, width, &theme))
            .child(separator(width, theme.dialog, m))
            .child(rcx.button_row(&[LINK_OK, LINK_CANCEL], width, &theme))
            .into_any_element();
        DialogView::new("Symbolic link", width, body)
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        if end == DialogEnd::Done {
            shell.make_link(self.kind, &self.name, self.existing.value(), self.target.value(), cx);
        }
    }

    dialog_any!();
}

/// Маска для позначення або фільтра: quick-діалог без кнопок — поле, під ним
/// дві колонки прапорців.
pub(crate) struct MaskDialog {
    pub kind: MaskKind,
    /// Панель: для фільтра з меню — панель цього меню.
    pub side: Side,
    pub input: Input,
    pub flags: mc_panel::MaskFlags,
}

/// Віджети маски в порядку MC: поле, Files only, Using shell patterns, Case
/// sensitive (`panel.c:2543`).
const MASK_FIELD: WidgetId = 0;
const MASK_FILES_ONLY: WidgetId = 1;
const MASK_SHELL: WidgetId = 2;
const MASK_CASE: WidgetId = 3;

impl Dialog for MaskDialog {
    /// Кнопок нема, як у MC: Enter — відповідь, Esc — скасування.
    fn widgets(&self) -> Vec<Widget> {
        vec![
            Widget::field(MASK_FIELD),
            Widget::check(MASK_FILES_ONLY, "&Files only"),
            Widget::check(MASK_SHELL, "&Using shell patterns"),
            Widget::check(MASK_CASE, "&Case sensitive"),
        ]
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        (id == MASK_FIELD).then_some(&mut self.input)
    }

    fn toggled(&mut self, id: WidgetId, _: &mut DialogCx) {
        match id {
            MASK_FILES_ONLY => self.flags.files_only = !self.flags.files_only,
            MASK_SHELL => self.flags.shell_patterns = !self.flags.shell_patterns,
            MASK_CASE => self.flags.case_sensitive = !self.flags.case_sensitive,
            _ => {}
        }
    }

    fn fields(&self) -> Vec<&Input> {
        vec![&self.input]
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        // `quick_dialog`: колонки завширшки з найдовший прапорець (`Using
        // shell patterns`, 24), діалог — `2 * 24 + 7`; це більше за задані 50.
        let width = (2 * 24 + 7 - 6usize).min(rcx.columns.saturating_sub(6)).max(20);
        let half = (width + 6 - 7) / 2 + 1;
        let flag = |id: WidgetId, checked: bool| div().flex_none().w(m.width_of(half)).child(rcx.checkbox(id, checked, &theme));
        let body = div()
            .flex()
            .flex_col()
            .child(rcx.field(MASK_FIELD, &self.input, width, &theme))
            .child(div().flex().child(flag(MASK_FILES_ONLY, self.flags.files_only)).child(flag(MASK_CASE, self.flags.case_sensitive)))
            .child(flag(MASK_SHELL, self.flags.shell_patterns))
            .into_any_element();
        let title = match self.kind {
            MaskKind::Select => "Select",
            MaskKind::Unselect => "Unselect",
            MaskKind::Filter => "Filter",
        };
        DialogView::new(title, width, body).at(Place::TryUp)
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, _: &mut Window, _: &mut Context<McShell>) {
        if end != DialogEnd::Done {
            return;
        }
        let MaskDialog { kind, side, input, flags, .. } = *self;
        let text = input.value().to_string();
        shell.last_mask[kind as usize] = text.clone();
        // Порожня маска — `SELECT_RESET`: виділення не змінюється, фільтр
        // знімається.
        if text.is_empty() {
            if kind == MaskKind::Filter {
                shell.list_mut(side).set_filter(None);
            }
            return;
        }
        let Ok(mask) = mc_panel::Mask::new(&text, flags) else {
            shell.modals.error("Malformed regular expression");
            return;
        };
        match kind {
            MaskKind::Select | MaskKind::Unselect => {
                shell.select_flags = flags;
                shell.list_mut(side).mark_by_mask(&mask, kind == MaskKind::Select);
            }
            MaskKind::Filter => {
                shell.filter_flags = flags;
                shell.list_mut(side).set_filter(Some(mask));
            }
        }
    }

    dialog_any!();
}
