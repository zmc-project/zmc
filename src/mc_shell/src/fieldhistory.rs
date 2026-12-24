//! Історія полів діалогів (B-019): записи — у файлі `history` валізи, секція
//! на поле з назвою історії MC; без валізи — у пам'яті вікна. Alt-p / Alt-n
//! веде саме поле (`Input`), Alt-h — список поверх діалогу.

use super::*;

/// Заголовок списку історії поля (`history_show`).
pub(crate) const FIELD_HISTORY: &str = "History";

impl McShell {
    /// Записи історії поля `name`, від старих до свіжих.
    pub(crate) fn field_history(&self, name: &str) -> Vec<String> {
        self.field_histories.get(name)
    }

    /// Поле з історією `name`: її записи — у полі.
    pub(crate) fn history_input(&self, value: impl Into<String>, width: usize, name: &'static str) -> Input {
        Input::new(value, width).with_history(name, self.field_history(name))
    }

    /// Значення в історію поля `name` — у пам'ять і у валізу. Що саме йде,
    /// вирішує поле (`Input::history_entry`).
    pub(crate) fn remember_field(&mut self, name: &'static str, value: String, cx: &mut Context<Self>) {
        // Пароль адреси в історію не йде ні з якого поля (R-168).
        let value = crate::sftp::strip_passwords(&value);
        self.field_histories.push(name, &value);
        self.valise_history_push(crate::valise::HistoryRecord::Field(name, value), cx);
    }

    /// Alt-h у полі діалогу: список історії поверх діалогу; вибране — у поле
    /// (`input_history_show`).
    pub(crate) fn field_history_list(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some((items, current)) = self.input_field().map(|input| (input.history_entries().to_vec(), input.history_pos())) else {
            return false;
        };
        // Діалог уже лежить на іншому (піддіалоги hotlist): списку нема де стати.
        if items.is_empty() || self.modals.under_ticket().is_some() {
            return false;
        }
        let (rows, columns) = (self.screen_rows(window), self.window_columns(window));
        // Список — поверх діалогу: той лишається під ним, і вибране — у
        // його поле за квитком.
        let dialog = self.modals.top_ticket();
        self.show_history(FIELD_HISTORY, crate::chooser::ChooserKeys::Plain, items, current, (rows / 2, columns / 4), window, move |this, end, chosen, _, cx| {
            if let (crate::chooser::ChooserEnd::Chosen(_), Some(dialog)) = (end, dialog) {
                this.field_history_chosen(dialog, chosen, cx);
            }
        });
        cx.notify();
        true
    }

    /// Вибір у списку історії поля: запис — у поле у фокусі діалогу
    /// `dialog`, хоч би якого виду він був.
    pub(crate) fn field_history_chosen(&mut self, dialog: crate::modals::Ticket, chosen: String, cx: &mut Context<Self>) {
        let written = self.modals.current_field(dialog).map(|input| input.set_from_history(chosen.clone()));
        // Діалог старого виду — поле верхнього, лише коли верхній — він сам:
        // знятого діалогу поле не чуже (DC-2.3, R-575).
        if written.is_none()
            && self.modals.top_ticket() == Some(dialog)
            && let Some(input) = self.input_field()
        {
            input.set_from_history(chosen);
        }
        cx.notify();
    }

}
