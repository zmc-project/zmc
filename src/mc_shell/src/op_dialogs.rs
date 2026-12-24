//! Питання файлової операції (bigjob entities EN-12): «File exists»
//! (`overwrite_query_dialog`, `filegui.c:422`) і помилка операції
//! (`real_do_file_error`, `file.c:929`). Відповідь — задачі, що питала:
//! Abort і скасування зупиняють операцію в самій задачі.

use super::*;
use crate::dialog::{Dialog, DialogCx, DialogEnd, DialogKey, DialogView, Place, RenderCx, dialog_any};
use crate::dialog_base::{Widget, WidgetId};

/// Помилка операції: Ignore, Ignore all, Retry, Abort.
pub(crate) struct OpErrorDialog {
    text: String,
    reply: Option<futures::channel::oneshot::Sender<mc_fileops::OnError>>,
    choice: mc_fileops::OnError,
}

impl OpErrorDialog {
    pub(crate) fn new(text: String, reply: futures::channel::oneshot::Sender<mc_fileops::OnError>) -> Self {
        Self { text, reply: Some(reply), choice: mc_fileops::OnError::Abort }
    }

    pub(crate) fn boxed(self) -> Box<dyn crate::dialog::Dialog> {
        Box::new(self)
    }

    fn answer(&mut self, choice: mc_fileops::OnError) -> DialogKey {
        self.choice = choice;
        DialogKey::Done
    }

    /// Відповідь за кінцем діалогу. Abort — кнопкою чи Esc (кнопка
    /// скасування, `real_query_dialog` MC: `B_CANCEL` → `FILE_ABORT`) —
    /// зупиняє операцію задача, що питала. Знято ззовні (повтор, `closed`, скидання) — жодної:
    /// канал відповіді зникає разом із діалогом, питання лишається в Opsbox
    /// (SPEC transitions TS-1.5).
    fn respond(&mut self, end: DialogEnd) {
        if end == DialogEnd::Dismissed {
            self.reply = None;
            return;
        }
        let choice = if end == DialogEnd::Done { self.choice } else { mc_fileops::OnError::Abort };
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(choice);
        }
    }
}

impl Dialog for OpErrorDialog {
    fn context(&self) -> &'static str {
        "operror"
    }

    /// Кнопки `QUERY_ERROR`: звичайні, як у `query_dialog`; Abort —
    /// скасування.
    fn widgets(&self) -> Vec<Widget> {
        crate::modal::QUERY_ERROR.iter().enumerate().map(|(i, label)| if i == 3 { Widget::button(i, *label).cancel() } else { Widget::button(i, *label) }).collect()
    }

    fn pressed(&mut self, id: WidgetId, _: &mut DialogCx) -> DialogKey {
        use mc_fileops::OnError::*;
        self.choice = [Skip, IgnoreAll, Retry, Abort][id.min(3)];
        DialogKey::Pass
    }

    /// Відповіді — і з палітри.
    fn action(&mut self, action: &dyn gpui::Action, _: &mut DialogCx) -> DialogKey {
        let any = action.as_any();
        if any.is::<ErrorSkip>() {
            self.answer(mc_fileops::OnError::Skip)
        } else if any.is::<ErrorIgnoreAll>() {
            self.answer(mc_fileops::OnError::IgnoreAll)
        } else if any.is::<ErrorRetry>() {
            self.answer(mc_fileops::OnError::Retry)
        } else {
            DialogKey::Pass
        }
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(true);
        let width = crate::modal::query_width("Error", &self.text, &crate::modal::QUERY_ERROR).min(rcx.columns.saturating_sub(6)).max(1);
        let body = rcx.query_body(&self.text, width, &[0, 1, 2, 3], &theme);
        let rows = self.text.lines().count() + 6;
        DialogView::new("Error", width, body).error(true).at(Place::Query(rows)).keyed(rows)
    }

    fn finish(mut self: Box<Self>, end: DialogEnd, _: &mut McShell, _: &mut Window, _: &mut Context<McShell>) {
        self.respond(end);
    }

    dialog_any!();
}

/// «File exists»: два блоки з іменем, розміром і датою, питання про цей
/// файл і про всі наступні, `Abort`.
pub(crate) struct ConflictDialog {
    /// Фокус на No (`safe_overwrite`), інакше на Yes.
    focus_no: bool,
    /// Запит фонового завдання: «Background process: File exists».
    background: bool,
    source: mc_fileops::FileInfo,
    target: mc_fileops::FileInfo,
    /// `Don't overwrite with zero length file`: прапорець у діалозі, а не
    /// відповідь — він міняє сенс наступних відповідей (`file_op_context`).
    zero_guard: bool,
    reply: Option<futures::channel::oneshot::Sender<mc_fileops::Answer>>,
    choice: mc_fileops::Overwrite,
}

impl ConflictDialog {
    pub(crate) fn new(
        source: mc_fileops::FileInfo,
        target: mc_fileops::FileInfo,
        focus_no: bool,
        background: bool,
        reply: futures::channel::oneshot::Sender<mc_fileops::Answer>,
    ) -> Self {
        // Enter не на кнопці — кнопка, що була б у фокусі: Yes, а з
        // `safe_overwrite` — No.
        let choice = if focus_no { mc_fileops::Overwrite::No } else { mc_fileops::Overwrite::Yes };
        Self { focus_no, background, source, target, zero_guard: false, reply: Some(reply), choice }
    }

    pub(crate) fn boxed(self) -> Box<dyn crate::dialog::Dialog> {
        Box::new(self)
    }

    fn answer(&mut self, choice: mc_fileops::Overwrite) -> DialogKey {
        self.choice = choice;
        DialogKey::Done
    }

}

/// Віджети «File exists» у порядку `overwrite_query_dialog`: кнопки про цей
/// файл, прапорець, кнопки про всі наступні, Abort.
const CF_YES: WidgetId = 0;
const CF_NO: WidgetId = 1;
const CF_APPEND: WidgetId = 2;
const CF_REGET: WidgetId = 3;
const CF_ZERO: WidgetId = 4;
const CF_ALL: WidgetId = 5;
const CF_ABORT: WidgetId = 10;

/// Відповідь кнопки `id`.
fn conflict_choice(id: WidgetId) -> mc_fileops::Overwrite {
    use mc_fileops::Overwrite::*;
    match id {
        CF_YES => Yes,
        CF_NO => No,
        CF_APPEND => Append,
        CF_REGET => Reget,
        5 => All,
        6 => Older,
        7 => None,
        8 => Smaller,
        9 => SizeDiffers,
        _ => Abort,
    }
}

impl Dialog for ConflictDialog {
    fn context(&self) -> &'static str {
        "conflict"
    }

    /// Append і Reget — лише коли файл можна дописати чи докачати.
    fn widgets(&self) -> Vec<Widget> {
        let (append, reget) = mc_fileops::FileInfo::resume_choices(&self.source, &self.target);
        let mut widgets = vec![Widget::button(CF_YES, "&Yes"), Widget::button(CF_NO, "&No")];
        if append {
            widgets.push(Widget::button(CF_APPEND, "A&ppend"));
        }
        if reget {
            widgets.push(Widget::button(CF_REGET, "&Reget"));
        }
        widgets.push(Widget::check(CF_ZERO, "Don't overwrite with &zero length file"));
        for (i, label) in ["A&ll", "&Older", "Non&e", "S&maller", "&Size differs"].into_iter().enumerate() {
            widgets.push(Widget::button(CF_ALL + i, label));
        }
        widgets.push(Widget::button(CF_ABORT, "&Abort").cancel());
        widgets
    }

    fn initial_focus(&self) -> Option<WidgetId> {
        Some(if self.focus_no { CF_NO } else { CF_YES })
    }

    fn toggled(&mut self, _: WidgetId, _: &mut DialogCx) {
        self.zero_guard = !self.zero_guard;
    }

    fn pressed(&mut self, id: WidgetId, _: &mut DialogCx) -> DialogKey {
        self.choice = conflict_choice(id);
        DialogKey::Pass
    }

    /// Відповіді — і з палітри; відсутньої кнопки — нічого.
    fn action(&mut self, action: &dyn gpui::Action, _: &mut DialogCx) -> DialogKey {
        use mc_fileops::Overwrite;
        let any = action.as_any();
        let (append, reget) = mc_fileops::FileInfo::resume_choices(&self.source, &self.target);
        if any.is::<ConflictYes>() {
            self.answer(Overwrite::Yes)
        } else if any.is::<ConflictNo>() {
            self.answer(Overwrite::No)
        } else if any.is::<ConflictAppend>() {
            if append { self.answer(Overwrite::Append) } else { DialogKey::Taken }
        } else if any.is::<ConflictReget>() {
            if reget { self.answer(Overwrite::Reget) } else { DialogKey::Taken }
        } else if any.is::<ConflictAll>() {
            self.answer(Overwrite::All)
        } else if any.is::<ConflictOlder>() {
            self.answer(Overwrite::Older)
        } else if any.is::<ConflictNone>() {
            self.answer(Overwrite::None)
        } else if any.is::<ConflictSmaller>() {
            self.answer(Overwrite::Smaller)
        } else if any.is::<ConflictSizeDiffers>() {
            self.answer(Overwrite::SizeDiffers)
        } else if any.is::<ConflictAbort>() {
            self.answer(Overwrite::Abort)
        } else if any.is::<ConflictZeroGuard>() {
            self.zero_guard = !self.zero_guard;
            DialogKey::Taken
        } else {
            DialogKey::Pass
        }
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let shell = rcx.shell;
        let theme = rcx.theme(true);
        let m = rcx.metrics();
        // `overwrite_query_dialog`: `max (60 - 6, ряди кнопок, підписи)`.
        // Найширший завжди нижній ряд кнопок — 55 знакомісць.
        let width = mc_widget::buttons_width(&[("A&ll", false), ("&Older", false), ("Non&e", false), ("S&maller", false), ("&Size differs", false)])
            .max(54)
            .min(rcx.columns.saturating_sub(6));
        // Координати MC — від краю діалогу, вміст починається з колонки 3.
        const GAP: usize = 1;
        // Ім'я — повний шлях із `~` (`VPF_STRIP_HOME`), обрізаний посередині.
        let name_line = |label: &str, info: &mc_fileops::FileInfo| {
            let path = shell.host_facts().tilde(&info.path.as_path().into()).display();
            let room = width.saturating_sub(mc_text::display_width(label) + GAP);
            let path = mc_text::truncate_middle(&path, room);
            rcx.text(pad_right(&format!("{label} {path}"), width), theme.dialog, Some(width))
        };
        // Розмір закінчується посередині діалогу (`dlg_width / 2`), дата —
        // біля правої межі вмісту.
        let size_line = |info: &mc_fileops::FileInfo| {
            let size = mc_panel::size_trunc(info.size, 19);
            let date = mc_panel::file_date(info.mtime);
            let size_end = ((width + 6) / 2).saturating_sub(3);
            let size_at = size_end.saturating_sub(mc_text::display_width(&size));
            let date_at = width.saturating_sub(mc_text::display_width(&date));
            let left = format!("{}{size}", " ".repeat(size_at));
            rcx.text(format!("{}{date}", pad_right(&left, date_at)), theme.dialog, Some(width))
        };
        let (append, reget) = mc_fileops::FileInfo::resume_choices(&self.source, &self.target);
        let mut this_file = vec![CF_YES, CF_NO];
        if append {
            this_file.push(CF_APPEND);
        }
        if reget {
            this_file.push(CF_REGET);
        }
        let row = |ids: &[WidgetId]| rcx.button_row(ids, width, &theme);
        let body = div()
            .flex()
            .flex_col()
            .child(name_line("New     :", &self.source))
            .child(size_line(&self.source))
            .child(name_line("Existing:", &self.target))
            .child(size_line(&self.target))
            .child(separator(width, theme.dialog, m))
            .child(centered_line("Overwrite this file?", width, theme.dialog, m))
            .child(row(&this_file))
            .child(separator(width, theme.dialog, m))
            .child(centered_line("Overwrite all files?", width, theme.dialog, m))
            .child(rcx.checkbox(CF_ZERO, self.zero_guard, &theme))
            .child(row(&[CF_ALL, CF_ALL + 1, CF_ALL + 2, CF_ALL + 3, CF_ALL + 4]))
            .child(separator(width, theme.dialog, m))
            .child(row(&[CF_ABORT]))
            .into_any_element();
        let title = if self.background { "Background process: File exists" } else { "File exists" };
        DialogView::new(title, width, body).error(true).at(Place::Center)
    }

    fn finish(mut self: Box<Self>, end: DialogEnd, _: &mut McShell, _: &mut Window, _: &mut Context<McShell>) {
        self.respond(end);
    }

    dialog_any!();
}

impl ConflictDialog {
    /// Відповідь за кінцем діалогу. Abort людини — кнопкою чи Esc — зупиняє
    /// операцію задача, що питала; діалог, знятий ззовні (повтор, `closed`,
    /// скидання), не відповідає нічим — питання лишається в Opsbox (SPEC
    /// transitions TS-1.5).
    fn respond(&mut self, end: DialogEnd) {
        if end == DialogEnd::Dismissed {
            self.reply = None;
            return;
        }
        let choice = if end == DialogEnd::Done { self.choice } else { mc_fileops::Overwrite::Abort };
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(mc_fileops::Answer { overwrite: choice, skip_zero_length: self.zero_guard });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> mc_fileops::FileInfo {
        mc_fileops::FileInfo { path: "a".into(), size: 1, mtime: 0, is_dir: false }
    }

    /// TS-1.5: знятий ззовні діалог питання не відповідає нічим — у
    /// `mc_session` це `answered = false`, а не Abort; Esc — відповідь
    /// Abort (кнопка скасування, DB-3.2), операцію перериває задача.
    #[test]
    fn знятий_діалог_не_відповідає_abort() {
        let (reply, answer) = futures::channel::oneshot::channel();
        ConflictDialog::new(info(), info(), false, false, reply).respond(DialogEnd::Dismissed);
        assert!(futures::executor::block_on(answer).is_err(), "канал кинуто — відповіді нема");

        let (reply, answer) = futures::channel::oneshot::channel();
        OpErrorDialog::new("x".into(), reply).respond(DialogEnd::Dismissed);
        assert!(futures::executor::block_on(answer).is_err());

        let (reply, answer) = futures::channel::oneshot::channel();
        ConflictDialog::new(info(), info(), false, false, reply).respond(DialogEnd::Cancelled);
        assert!(matches!(futures::executor::block_on(answer), Ok(mc_fileops::Answer { overwrite: mc_fileops::Overwrite::Abort, .. })));

        let (reply, answer) = futures::channel::oneshot::channel();
        OpErrorDialog::new("x".into(), reply).respond(DialogEnd::Cancelled);
        assert_eq!(futures::executor::block_on(answer).ok(), Some(mc_fileops::OnError::Abort));
    }
}
