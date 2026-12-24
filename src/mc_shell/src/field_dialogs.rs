//! Діалоги з полями вводу (bigjob entities EN-12): Make directory,
//! Goto переглядача, Link і Symbolic link, маска позначення й фільтра.

use super::*;
use crate::dialog::{Dialog, DialogCx, DialogEnd, DialogView, Place, RenderCx, dialog_any};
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
        // `~` і абсолютний шлях — як у MC (`mkdir_cmd`, `input_expand_dialog`
        // розгортає тильду), а не каталог з іменем `~` (codeReview261006
        // #27); `$ЗМІННІ` — понад MC, тим самим правилом, що й `cd` у Prompt
        // (RE-4.1, §26.1).
        match shell.resolve_in_panel(&name, shell.active, crate::paths::Absolute::Local) {
            Ok(dir) => shell.make_dir_vfs(dir, name, cx),
            Err(bad) => {
                shell.modals.error(bad.to_string());
            }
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

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        if end != DialogEnd::Done {
            return;
        }
        // Непрочитне чи від'ємне значення — «Invalid value», як
        // `mcview_execute_cmd` (`actions_cmd.c:418`, R-156); порожнє поле MC
        // пропускає мовчки.
        let text = self.input.value();
        if !text.trim().is_empty() && matches!(crate::goto::viewer(text), None | Some(crate::goto::Goto::FromEnd(_))) {
            shell.modals.warning("Invalid value");
            cx.notify();
            return;
        }
        if let Some(goto) = crate::goto::viewer(self.input.value()) {
            shell.trail_leave(window, cx);
            shell.viewer_goto(goto, window, cx);
        }
    }

    dialog_any!();
}

/// Створення посилання (F-3.21, B-211, DR-519): один діалог на три різновиди —
/// `symlink_box` MC (`boxes.c:1164`) з перемикачем absolute / relative / hard.
/// Один файл — поле «на що вказує» і ім'я посилання; кілька позначених —
/// каталог цілі, як у F5, імена ті самі.
pub(crate) struct MakeLinkDialog {
    pub kind: LinkKind,
    /// Ім'я файлу в активній панелі чи «N files» — для показу.
    pub name: String,
    /// Що посилається: шляхи записів, а не імена для показу (PF-5.1, R-80).
    pub sources: Vec<mc_vfs::VfsPath>,
    /// Заповнення поля «на що вказує» для одного файла: повний шлях і
    /// відносний від каталогу іншої панелі; перемикач бере одне з них.
    pub absolute: String,
    pub relative: String,
    /// На що вкаже символьне посилання (лише один файл).
    pub existing: Input,
    /// Ім'я нового посилання; для кількох — каталог.
    pub target: Input,
}

/// Віджети Link.
const LINK_EXISTING: WidgetId = 0;
const LINK_TARGET: WidgetId = 1;
const LINK_KIND: WidgetId = 2;
const LINK_OK: WidgetId = 3;
const LINK_CANCEL: WidgetId = 4;
/// Пункти перемикача в порядку `LinkKind`.
const LINK_KINDS: [&str; 3] = ["&Absolute", "&Relative", "&Hard"];

fn kind_item(kind: LinkKind) -> usize {
    match kind {
        LinkKind::Symbolic => 0,
        LinkKind::SymbolicRelative => 1,
        LinkKind::Hard => 2,
    }
}

impl MakeLinkDialog {
    fn single(&self) -> bool {
        self.sources.len() == 1
    }
}

impl Dialog for MakeLinkDialog {
    /// Один файл — поле файла, на який вкаже посилання (для жорсткого — лише
    /// показ: жорстке вказує на сам файл, а не на шлях), і поле імені; кілька —
    /// поле каталогу. Далі перемикач і OK / Cancel.
    fn widgets(&self) -> Vec<Widget> {
        let mut widgets = Vec::new();
        if self.single() {
            widgets.push(Widget::field(LINK_EXISTING).enabled(self.kind != LinkKind::Hard));
        }
        widgets.extend([
            Widget::field(LINK_TARGET),
            Widget::radio(LINK_KIND, LINK_KINDS, kind_item(self.kind)),
            Widget::button(LINK_OK, "&OK").default(),
            Widget::button(LINK_CANCEL, "&Cancel").cancel(),
        ]);
        widgets
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        match id {
            LINK_EXISTING => Some(&mut self.existing),
            LINK_TARGET => Some(&mut self.target),
            _ => None,
        }
    }

    /// Перемикач заповнює поле «на що вказує» наново, як окремий вхід MC
    /// (Ctl-x s чи Ctl-x v) дав би своє заповнення.
    fn chosen(&mut self, id: WidgetId, item: usize, _: &mut DialogCx) {
        if id != LINK_KIND {
            return;
        }
        self.kind = match item {
            1 => LinkKind::SymbolicRelative,
            2 => LinkKind::Hard,
            _ => LinkKind::Symbolic,
        };
        let text = if self.kind == LinkKind::SymbolicRelative { self.relative.clone() } else { self.absolute.clone() };
        self.existing.set_value(&text);
    }

    /// Поле «на що вказує» жорсткого посилання — лише показ: в історію не
    /// пишеться (R-217).
    fn fields(&self) -> Vec<&Input> {
        if self.single() && self.kind != LinkKind::Hard { vec![&self.existing, &self.target] } else { vec![&self.target] }
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        // `symlink_box`: два поля з підписами над ними, між ними порожній
        // рядок (`QUICK_SEPARATOR (FALSE)`), лінія й OK/Cancel; `r.cols = 64`.
        let width = (64 - 6usize).min(rcx.columns.saturating_sub(6)).max(20);
        let line = |text: &str| rcx.text(pad_right(text, width), theme.dialog, Some(width));
        let mut body = div().flex().flex_col();
        if self.single() {
            body = body
                .child(line("Existing filename (filename symlink will point to):"))
                .child(rcx.field(LINK_EXISTING, &self.existing, width, &theme))
                .child(line(""))
                // Підпис поля імені — як у MC для свого різновиду: `symlink_box`
                // і «Link %s to:» `do_link`.
                .child(line(&if self.kind == LinkKind::Hard { format!("Link {} to:", mc_text::truncate_middle(&self.name, 46)) } else { "Symbolic link filename:".to_string() }))
                .child(rcx.field(LINK_TARGET, &self.target, width, &theme));
        } else {
            // Як «Copy %d files to:» F5.
            body = body.child(line(&format!("Link {} to:", self.name))).child(rcx.field(LINK_TARGET, &self.target, width, &theme));
        }
        let third = width / 3;
        let kinds = div().flex().child(rcx.radio_item(LINK_KIND, 0, third, &theme)).child(rcx.radio_item(LINK_KIND, 1, third, &theme)).child(rcx.radio_item(LINK_KIND, 2, width - 2 * third, &theme));
        let body = body
            .child(line(""))
            .child(kinds)
            .child(separator(width, theme.dialog, m))
            .child(rcx.button_row(&[LINK_OK, LINK_CANCEL], width, &theme))
            .into_any_element();
        DialogView::new("Link", width, body)
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        if end != DialogEnd::Done {
            return;
        }
        if self.single() {
            shell.make_link(self.kind, self.sources[0].clone(), self.existing.value(), self.target.value(), cx);
        } else {
            let target = self.target.value().to_string();
            shell.make_links(self.kind, self.sources, &target, cx);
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
