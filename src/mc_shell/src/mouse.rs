//! Миша в меню й діалогах, як у MC: кнопка — натиснути, рядок списку —
//! вибрати (подвійний клік — виконати), меню — заголовок і пункт. Меню й
//! діалоги затуляють те, що під ними: клік не проходить крізь них до панелі.

use super::*;

impl McShell {
    /// Слухач події для елемента, що будується без `Context`: зміни — у
    /// самому `McShell`.
    pub(crate) fn on<E: 'static>(
        &self,
        f: impl Fn(&mut McShell, &E, &mut Window, &mut Context<McShell>) + 'static,
    ) -> impl Fn(&E, &mut Window, &mut App) + 'static {
        let this = self.this.clone();
        move |event, window, cx| {
            this.update(cx, |shell, cx| f(shell, event, window, cx)).ok();
        }
    }

    /// Кліки рядків списків `mc_widget` — сюди; кнопки клікає база діалогу.
    pub(crate) fn install_click_handlers(&mut self, cx: &mut Context<Self>) {
        self.this = cx.entity().downgrade();
        let this = self.this.clone();
        let row: mc_widget::RowClick = std::rc::Rc::new(move |target, index, clicks, window, cx| {
            this.update(cx, |shell, cx| {
                if let Some(target) = target {
                    shell.row_target(target, index, clicks, window, cx);
                }
            })
            .ok();
        });
        mc_widget::set_row_click(row);
    }

}

