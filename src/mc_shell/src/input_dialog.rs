//! `input_dialog` (`wtools.c:149`, bigjob entities EN-12): підпис над полем,
//! поле на всю ширину, лінія й `[< OK >] [ Cancel ]`. Відповідь —
//! продовження, яке задав той, хто питав; скасування його не кличе.

use super::*;
use crate::dialog::{Dialog, DialogEnd, DialogView, RenderCx, dialog_any};
use crate::dialog_base::{Widget, WidgetId};

type Then = Box<dyn FnOnce(&mut McShell, String, &mut Window, &mut Context<McShell>)>;
type Cancelled = Box<dyn FnOnce(&mut McShell, &mut Window, &mut Context<McShell>)>;

pub(crate) struct InputDialog {
    title: String,
    label: String,
    input: Input,
    then: Option<Then>,
    /// Що робити на скасування людиною (Esc); зняття ззовні його не кличе.
    cancelled: Option<Cancelled>,
    /// Рядок над підписом, що може з'явитися вже після показу (відповідь
    /// Opsbox): порожній — рядка нема.
    note: Option<std::rc::Rc<std::cell::RefCell<String>>>,
}

impl InputDialog {
    pub(crate) fn new(
        title: impl Into<String>,
        label: String,
        input: Input,
        then: impl FnOnce(&mut McShell, String, &mut Window, &mut Context<McShell>) + 'static,
    ) -> Self {
        Self { title: title.into(), label, input, then: Some(Box::new(then)), cancelled: None, note: None }
    }

    pub(crate) fn boxed(self) -> Box<dyn crate::dialog::Dialog> {
        Box::new(self)
    }

    /// Продовження на скасування людиною (Esc); діалог, знятий ззовні, його
    /// не викликає (SPEC transitions TS-1.5).
    pub(crate) fn on_cancel(mut self, cancelled: impl FnOnce(&mut McShell, &mut Window, &mut Context<McShell>) + 'static) -> Self {
        self.cancelled = Some(Box::new(cancelled));
        self
    }

    /// Рядок над підписом, який заповнять пізніше (PJ-3.4); хто заповнює,
    /// той і кличе `cx.notify()`.
    pub(crate) fn note(mut self, note: std::rc::Rc<std::cell::RefCell<String>>) -> Self {
        self.note = Some(note);
        self
    }
}

/// Віджети діалогу з одним полем: поле, `[< OK >]`, `[ Cancel ]`.
pub(crate) const FIELD: WidgetId = 0;
pub(crate) const OK: WidgetId = 1;
pub(crate) const CANCEL: WidgetId = 2;

pub(crate) fn field_widgets() -> Vec<Widget> {
    vec![Widget::field(FIELD), Widget::button(OK, "&OK").default(), Widget::button(CANCEL, "&Cancel").cancel()]
}

/// Тіло `input_dialog` діалогу на базі: підпис над полем, лінія й OK /
/// Cancel — віджети `field_widgets`.
pub(crate) fn field_body(rcx: &RenderCx, label: &str, input: &Input, width: usize, theme: &Theme) -> AnyElement {
    let m = rcx.metrics();
    div()
        .flex()
        .flex_col()
        .child(rcx.text(pad_right(label, width), theme.dialog, Some(width)))
        .child(rcx.field(FIELD, input, width, theme))
        .child(separator(width, theme.dialog, m))
        .child(rcx.button_row(&[OK, CANCEL], width, theme))
        .into_any_element()
}

/// Рядки не ширші за `width` з цілих слів; слово, ширше за рядок,
/// обрізається.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(line) if mc_text::display_width(line) + 1 + mc_text::display_width(word) <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(mc_text::truncate_right(word, width)),
        }
    }
    lines
}

impl Dialog for InputDialog {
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
        let width = crate::modal::input_dialog_width(&self.label, rcx.columns).min(rcx.columns.saturating_sub(6)).max(20);
        let body = field_body(rcx, &self.label, &self.input, width, &theme);
        let note = self.note.as_ref().map(|note| note.borrow().clone()).filter(|note| !note.is_empty());
        let body = match note {
            Some(note) => div()
                .flex()
                .flex_col()
                .children(wrap_words(&note, width).into_iter().map(|line| rcx.text(pad_right(&line, width), theme.dialog, Some(width))))
                .child(body)
                .into_any_element(),
            None => body,
        };
        DialogView::new(self.title.clone(), width, body)
    }

    fn finish(mut self: Box<Self>, end: DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        if end == DialogEnd::Done
            && let Some(then) = self.then.take()
        {
            then(shell, self.input.value().to_string(), window, cx);
        }
        if end == DialogEnd::Cancelled
            && let Some(cancelled) = self.cancelled.take()
        {
            cancelled(shell, window, cx);
        }
    }

    dialog_any!();
}

#[cfg(test)]
mod tests {
    use super::wrap_words;

    #[test]
    fn перенос_за_словами() {
        assert_eq!(wrap_words("Claude Code has 2 chats", 11), ["Claude Code", "has 2 chats"]);
        assert_eq!(wrap_words("a  b", 10), ["a b"]);
        assert!(wrap_words("", 10).is_empty());
    }
}
