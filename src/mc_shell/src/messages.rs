//! Найпростіші діалоги (bigjob entities EN-12): повідомлення, заглушка
//! очікування на хост і «Insert literal» редактора.

use super::*;
use crate::dialog::{Dialog, DialogCx, DialogEnd, DialogKey, DialogView, Place, RenderCx, dialog_any};
use crate::dialog_base::Widget;
use crate::modal::Level;

/// Повідомлення (`message`): заголовок, текст; червоне — помилка.
/// Повідомлення із заголовком: єдине місце, де воно складається.
pub(crate) fn message(title: impl Into<String>, body: impl Into<String>) -> Box<dyn Dialog> {
    message_at(Level::Info, title, body)
}

fn message_at(level: Level, title: impl Into<String>, body: impl Into<String>) -> Box<dyn Dialog> {
    let (title, body) = (title.into(), body.into());
    crate::moves::event(format!("message {level:?} «{title}»: {}", body.replace('\n', " / ")));
    Box::new(MessageDialog { level, title, body })
}

/// Повідомлення про помилку: заголовок «Error» і червоний — лише тут.
pub(crate) fn error(body: impl Into<String>) -> Box<dyn Dialog> {
    message_at(Level::Error, "Error", body)
}

pub(crate) fn warning(body: impl Into<String>) -> Box<dyn Dialog> {
    message_at(Level::Warning, "Warning", body)
}

pub(crate) struct MessageDialog {
    pub level: Level,
    pub title: String,
    pub body: String,
}

/// Кнопка `[ OK ]` повідомлення (`message`, `wtools.c:407`): звичайна, як
/// кнопки `query_dialog`, і вона ж — скасування.
const MESSAGE_OK: usize = 0;

impl Dialog for MessageDialog {
    fn widgets(&self) -> Vec<Widget> {
        vec![Widget::button(MESSAGE_OK, "&OK").cancel()]
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let error = self.level == Level::Error;
        let theme = rcx.theme(error);
        let width = crate::modal::query_width(&self.title, &self.body, &["&OK"]).min(rcx.columns.saturating_sub(6)).max(1);
        let body = rcx.query_body(&self.body, width, &[MESSAGE_OK], &theme);
        let rows = self.body.lines().count() + 6;
        DialogView::new(self.title.clone(), width, body).error(error).at(Place::Query(rows)).keyed(rows)
    }

    fn finish(self: Box<Self>, _: DialogEnd, _: &mut McShell, _: &mut Window, _: &mut Context<McShell>) {}

    dialog_any!();
}

/// Що робить Esc на заглушці `wait_for`.
pub(crate) type OnCancel = Box<dyn FnOnce(&mut McShell, &mut Context<McShell>)>;

/// Заглушка очікування (O-1.4): тримає клавіші, поки дія чекає відповіді, —
/// сама не малюється. Видно її очікування (`notice`) блоком
/// «Waiting for… N s / Press Esc to cancel» (`waits.rs`), коли відповідь
/// затягнулась. Esc знімає її завжди (DB-3.3): відповідь, що прийде потім,
/// відкидається, а задача з файлами (`cancelled`) скасовується. Enter її не
/// знімає.
pub(crate) struct WaitDialog {
    /// Кінець задачі з файлами: Esc її скасовує (DB-3.4, AO-3.4).
    pub cancelled: Option<std::rc::Rc<crate::call::FsTaskEnd>>,
    /// Кінцевий стан вікна на Esc (`wait_for`, SO-1.8).
    pub on_cancel: Option<OnCancel>,
    /// Очікування на обліку вікна: знімається разом із заглушкою.
    pub _notice: Option<crate::waits::WaitGuard>,
    /// Робота, на яку чекає заглушка (codeReview261018 R-50): заглушка нею
    /// володіє. Esc кидає заглушку, а з нею задачу й усе, що та тримає, —
    /// з'єднання, продовження; дочекана робота свою задачу відпускає
    /// (`Modals::release_work`).
    pub work: Option<gpui::Task<()>>,
}

impl Dialog for WaitDialog {
    /// Власний віджет без підписів: Enter на заглушці нічого не робить.
    fn widgets(&self) -> Vec<Widget> {
        vec![Widget::own(0)]
    }

    fn action(&mut self, action: &dyn gpui::Action, _: &mut DialogCx) -> DialogKey {
        if action.as_any().is::<DialogOk>() { DialogKey::Taken } else { DialogKey::Pass }
    }

    /// Не малюється (`McShell::render_modal`); вигляд — блок очікування.
    fn render(&self, _: &RenderCx) -> DialogView {
        DialogView::new("", 0, div().into_any_element())
    }

/// Esc на заглушці задачі з файлами — скасування: позначки й панелі —
    /// одразу, а не коли задача дійде до кінця (DB-3.4).
    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        if end != DialogEnd::Cancelled {
            return;
        }
        if let Some(cancelled) = self.cancelled {
            cancelled.cancel();
            shell.attrs_abort();
            shell.file_attrs_finish(cx);
        }
        if let Some(on_cancel) = self.on_cancel {
            on_cancel(shell, cx);
        }
    }

    dialog_any!();
}

/// Підпис діалогу «Insert literal».
const LITERAL_QUERY: &str = "Press any key:";

/// «Insert literal» редактора (`editcmd_dialog_raw_key_query`): будь-яка
/// клавіша — керувальний знак у курсор (`keycode_to_cntrl`); клавіша без
/// нього лише закриває діалог.
pub(crate) struct InsertLiteralDialog {
    code: Option<char>,
}

impl InsertLiteralDialog {
    pub(crate) fn new() -> Self {
        Self { code: None }
    }
}

impl Dialog for InsertLiteralDialog {
    fn context(&self) -> &'static str {
        "rawkey"
    }

    fn key(&mut self, key: &gpui::Keystroke, _: &mut DialogCx) -> DialogKey {
        // Самі модифікатори — ще не клавіша.
        if matches!(key.key.as_str(), "shift" | "control" | "alt" | "platform" | "function") {
            return DialogKey::Taken;
        }
        self.code = crate::editformat::keycode_to_cntrl(key);
        DialogKey::Done
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(false);
        // `w = MAX (heading + 6, query + 3 * 2 + 1 + 2)` мінус рамки.
        let width = ("Insert literal".len() + 6).max(LITERAL_QUERY.len() + 9) - 6;
        let field = width.saturating_sub(LITERAL_QUERY.len() + 1);
        let body = div()
            .flex()
            .child(rcx.text(format!("{LITERAL_QUERY} "), theme.dialog, None))
            .child(rcx.text(" ".repeat(field), theme.input, Some(field)))
            .into_any_element();
        DialogView::new("Insert literal", width, body).at(Place::Center)
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        if end == DialogEnd::Done
            && let Some(code) = self.code
            && let Some(state) = shell.active_editor_mut()
        {
            state.insert_text(&code.to_string(), true, window, cx);
        }
    }

    dialog_any!();
}
