//! Загальне запитання `query_dialog` (bigjob entities EN-12): кнопки через
//! одне знакомісце, фокус стрілками й Tab, гаряча літера — відповідь.
//! Відповідь — продовження, яке задав той, хто питав: номер кнопки, а `None`
//! — Esc чи зняття ззовні; вид кінця — тим, кому важливо, чи це зняття
//! (`QueryDialog::ended`, SPEC transitions TS-1.5).

use super::*;
use crate::dialog::{Dialog, DialogCx, DialogEnd, DialogKey, DialogView, Place, RenderCx, dialog_any};
use crate::dialog_base::{Widget, WidgetId};

type Then = Box<dyn FnOnce(&mut McShell, Option<usize>, DialogEnd, &mut Window, &mut Context<McShell>)>;

pub(crate) struct QueryDialog {
    title: String,
    text: String,
    buttons: &'static [&'static str],
    focus: usize,
    /// `D_ERROR`: червоний діалог.
    error: bool,
    answer: Option<usize>,
    then: Option<Then>,
}

impl QueryDialog {
    pub(crate) fn new(
        title: impl Into<String>,
        text: String,
        buttons: &'static [&'static str],
        focus: usize,
        error: bool,
        then: impl FnOnce(&mut McShell, Option<usize>, &mut Window, &mut Context<McShell>) + 'static,
    ) -> Self {
        Self::ended(title, text, buttons, focus, error, move |shell, answer, _, window, cx| then(shell, answer, window, cx))
    }

    /// Як `new`, але продовження бачить і вид кінця: питання операції на
    /// зняття ззовні не відповідає нічим, а на Esc — Abort.
    pub(crate) fn ended(
        title: impl Into<String>,
        text: String,
        buttons: &'static [&'static str],
        focus: usize,
        error: bool,
        then: impl FnOnce(&mut McShell, Option<usize>, DialogEnd, &mut Window, &mut Context<McShell>) + 'static,
    ) -> Self {
        Self { title: title.into(), text, buttons, focus, error, answer: None, then: Some(Box::new(then)) }
    }

    /// Як модалка стека — для показу чи підміни за квитком.
    pub(crate) fn boxed(self) -> Box<dyn crate::dialog::Dialog> {
        Box::new(self)
    }

    fn answer(&mut self, index: usize) -> DialogKey {
        self.answer = Some(index);
        DialogKey::Done
    }
}

impl Dialog for QueryDialog {
    fn context(&self) -> &'static str {
        "query"
    }

    /// Кнопки — звичайні, як у `query_dialog`: Enter натискає ту, що у
    /// фокусі; кнопки скасування нема — Esc дає `None`.
    fn widgets(&self) -> Vec<Widget> {
        self.buttons.iter().enumerate().map(|(index, label)| Widget::button(index, *label)).collect()
    }

    fn initial_focus(&self) -> Option<WidgetId> {
        Some(self.focus)
    }

    fn pressed(&mut self, id: WidgetId, _: &mut DialogCx) -> DialogKey {
        self.answer(id)
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(self.error);
        let width = crate::modal::query_width(&self.title, &self.text, self.buttons).min(rcx.columns.saturating_sub(6)).max(1);
        let ids: Vec<WidgetId> = (0..self.buttons.len()).collect();
        let body = rcx.query_body(&self.text, width, &ids, &theme);
        let rows = self.text.lines().count() + 6;
        DialogView::new(self.title.clone(), width, body).error(self.error).at(Place::Query(rows)).keyed(rows)
    }

    fn finish(mut self: Box<Self>, end: DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        let answer = if end == DialogEnd::Done { self.answer } else { None };
        if let Some(then) = self.then.take() {
            then(shell, answer, end, window, cx);
        }
    }

    dialog_any!();
}
