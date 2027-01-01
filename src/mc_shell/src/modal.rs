//! Модальні діалоги: опис і показ (§7 специфікації).
//!
//! Поведінка — у `dialogs`: тут лише те, який діалог існує і як він
//! виглядає.

use super::*;

/// Шар модального діалогу (`render_modal`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Layer {
    /// Діалог під верхнім (`Modals::under`).
    Under,
    Top,
}

/// Вид повідомлення (`message (D_ERROR, …)` чи звичайне).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Info,
    Warning,
    Error,
}

/// Прямокутник списку історії в знакомісцях, разом із рамкою.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ListPlace {
    pub x: usize,
    pub y: usize,
    pub cols: usize,
    pub rows: usize,
}

impl ListPlace {
    /// Видимих рядків списку.
    pub fn lines(&self) -> usize {
        self.rows.saturating_sub(2)
    }
}

/// `history_dlg_reposition` (`history.c:78`): список під віджетом, а коли там
/// тісно — над ним; ширина — найдовший запис + 4. Друге значення — чи список
/// над віджетом (тоді свіжі записи внизу).
pub(crate) fn history_place(
    anchor_y: usize,
    anchor_x: usize,
    count: usize,
    max_width: usize,
    lines: usize,
    columns: usize,
) -> (ListPlace, bool) {
    let mut y = anchor_y;
    let mut he = count + 2;
    let above = he <= y || y > lines.saturating_sub(6);
    if above {
        he = he.min(y.saturating_sub(1));
        y -= he;
    } else {
        y += 1;
        he = he.min(lines.saturating_sub(y));
    }
    let mut x = anchor_x.saturating_sub(2);
    if anchor_x <= 2 {
        x = 0;
    }
    let mut wi = max_width + 4;
    if wi + x > columns {
        wi = wi.min(columns);
        x = columns - wi;
    }
    (ListPlace { x, y, cols: wi, rows: he }, above)
}

impl McShell {
    /// Відкриває історію як `history_show`: `items` — від старих до свіжих.
    /// `current` — запис, до якого дійшли Alt-p / Alt-n (`hd->current`):
    /// він і підсвічений; без нього — найсвіжіший.
    /// Вибраний рядок (чи клавіша над ним) — у `then` разом з його текстом.
    /// Список історії; `then` отримує вибраний рядок і його номер у `items`.
    pub(crate) fn show_history(
        &mut self,
        title: &'static str,
        keys: crate::chooser::ChooserKeys,
        mut items: Vec<String>,
        current: Option<usize>,
        anchor: (usize, usize),
        window: &Window,
        then: impl FnOnce(&mut McShell, crate::chooser::ChooserEnd, String, &mut Window, &mut Context<McShell>) + 'static,
    ) {
        if items.is_empty() {
            return;
        }
        let lines = self.screen_rows(window);
        let columns = self.metrics.columns_in(window.viewport_size().width);
        let max_width = items
            .iter()
            .map(|i| mc_text::display_width(i))
            .max()
            .unwrap_or(0)
            .max(mc_text::display_width("History") + 2);
        let (place, above) =
            history_place(anchor.0, anchor.1, items.len(), max_width, lines, columns);
        // Під віджетом свіжі записи згори; над ним — знизу, і вибраний
        // останній (`history_show`).
        if !above {
            items.reverse();
        }
        let newest = items.len() - 1;
        let current = current.filter(|&index| index <= newest).unwrap_or(newest);
        let selected = if above { current } else { newest - current };
        let top = selected.saturating_sub(place.lines().saturating_sub(1));
        let names = items.clone();
        let mut chooser = crate::chooser::ChooserDialog::new(title, items, move |this, end, window, cx| {
            // Номер — у порядку `items` викликача, хоч би як список лежав на
            // екрані: шлях за номером, а не розбором показаного (PF-1.2).
            let original = |index: usize| if above { index } else { newest.saturating_sub(index) };
            let (end, chosen) = match end {
                crate::chooser::ChooserEnd::Chosen(index) => (crate::chooser::ChooserEnd::Chosen(original(index)), names.get(index).cloned().unwrap_or_default()),
                crate::chooser::ChooserEnd::Row(command, index) => (crate::chooser::ChooserEnd::Row(command, original(index)), names.get(index).cloned().unwrap_or_default()),
                crate::chooser::ChooserEnd::Cancelled => (end, String::new()),
            };
            then(this, end, chosen, window, cx);
        })
        .keys(keys)
        .placed(place, "History", top);
        chooser.selected = selected;
        self.modals.show(chooser.boxed());
    }

    /// Діалоги, що в MC створюються з `WPOS_TRYUP`: `quick_dialog`
    /// (`quick.c:400`), `query_dialog` з `D_CENTER` (`wtools.c:250`) і списки
    /// (`listbox-window.c:77`). Решта — просто по центру.
    /// Чи лежить під запитанням інший діалог: тоді запитання стає на два
    /// рядки нижче від його верху (`query_default_callback`).
    pub(crate) fn has_dialog_under(&self) -> bool {
        self.modals.under_ticket().is_some()
    }

    /// Чи є діалог під верхнім: другий згори на стеку або hotlist під «Moving».
    pub(crate) fn has_under_layer(&self) -> bool {
        self.modals.under_ticket().is_some()
            || self.modals.top_as::<crate::hotlist::HotlistDialog>().is_some_and(|d| d.moving.is_some())
    }

    /// `layer` — який діалог малювати: верхній чи той, що під ним (MC лишає
    /// видимим діалог, з якого відкрито запитання чи піддіалог, — і вікно
    /// операції під її питанням).
    pub(crate) fn render_modal(&self, columns: usize, screen_rows: usize, layer: Layer) -> AnyElement {
        // Під «Moving …» hotlist на стеку один: на шарі під верхнім він малює
        // себе ж без «Moving».
        let ticket = match layer {
            Layer::Under => self.modals.under_ticket().or_else(|| self.modals.top_ticket()),
            Layer::Top => self.modals.top_ticket(),
        };
        match ticket {
            Some(ticket) => match self.modals.dialog(ticket) {
                // Заглушка очікування не малюється: її видно блоком (O-1.4).
                Some(dialog) if dialog.as_any().is::<crate::messages::WaitDialog>() => div().into_any_element(),
                Some(dialog) => self.render_dialog(dialog, ticket, columns, screen_rows, layer),
                None => div().into_any_element(),
            },
            None => div().into_any_element(),
        }
    }
}

/// Вікно операції (SPEC transitions TS-14): діалог стека модалок, що
/// малює стан операції `key`. Лежить під її питаннями. Skip і Suspend
/// діють і лишають вікно; Esc і Abort закривають його одразу, а операція
/// переривається сама, без вікна (bigjob dialog-base DB-3.5). Зняття ззовні
/// (зміна світу, Keep, кінець операції) операції не скасовує.
pub(crate) struct ProgressDialog {
    pub(crate) key: u64,
    /// Операцію призупинено: кнопка — `Con&tinue`. Ставить малювання зі
    /// стану операції.
    pub(crate) suspended: std::cell::Cell<bool>,
}

/// Кнопки вікна операції (`progress_buttons`, `filegui.c:239`).
const P_SKIP: crate::dialog_base::WidgetId = 0;
const P_SUSPEND: crate::dialog_base::WidgetId = 1;
const P_ABORT: crate::dialog_base::WidgetId = 2;

impl crate::dialog::Dialog for ProgressDialog {
    fn context(&self) -> &'static str {
        "operation"
    }

    fn widgets(&self) -> Vec<crate::dialog_base::Widget> {
        use crate::dialog_base::Widget;
        vec![
            Widget::button(P_SKIP, "&Skip").stays(),
            Widget::button(P_SUSPEND, if self.suspended.get() { "Con&tinue" } else { "S&uspend" }).stays(),
            Widget::button(P_ABORT, "&Abort").cancel(),
        ]
    }

    fn pressed(&mut self, id: crate::dialog_base::WidgetId, cx: &mut crate::dialog::DialogCx) -> crate::dialog::DialogKey {
        let key = self.key;
        if id != P_ABORT {
            cx.after(move |shell, _, cx| shell.press_operation(key, id, cx));
        }
        crate::dialog::DialogKey::Pass
    }

    /// Skip і Suspend — і з палітри.
    fn action(&mut self, action: &dyn gpui::Action, cx: &mut crate::dialog::DialogCx) -> crate::dialog::DialogKey {
        let any = action.as_any();
        let id = if any.is::<OpSkip>() {
            P_SKIP
        } else if any.is::<OpSuspend>() {
            P_SUSPEND
        } else {
            return crate::dialog::DialogKey::Pass;
        };
        let key = self.key;
        cx.after(move |shell, _, cx| shell.press_operation(key, id, cx));
        crate::dialog::DialogKey::Taken
    }

    /// Склад — за `file_progress_ui_create` (`filegui.c:861`): Source/Target,
    /// шкала файлу, рядок ETA файлу, лінія з `Total:`, загальна шкала,
    /// лічильник файлів, час із ETA і швидкістю.
    fn render(&self, rcx: &crate::dialog::RenderCx) -> crate::dialog::DialogView {
        let shell = rcx.shell;
        let theme = shell.theme.clone();
        // `r.cols = MAX (COLS * 2 / 3, buttons_width + 6)` мінус по три
        // знакомісця відступу з кожного боку (`x = 3`).
        let columns = rcx.columns;
        let width = (columns * 2 / 3).saturating_sub(6).max(34).min(columns.saturating_sub(6)).max(20);
        let Some(op) = shell.session.op(self.key).map(|op| &op.state) else {
            return crate::dialog::DialogView::new("", width, div().into_any_element()).at(crate::dialog::Place::Center);
        };
        self.suspended.set(op.suspended);
        let line = |text: String| {
            shell.text(
                // `truncFileStringSecure` = `path_trunc (s, cols - 10)`.
                pad_right(&mc_text::truncate_middle(&text, width), width),
                theme.dialog,
                Some(width),
            )
        };
        // `gauge_new (y, x + 3, dlg_width - (x + 3) * 2, ...)`:
        // шкала втоплена ще на три знакомісця з кожного боку.
        // `classic_progressbar` вимкнено й активна права панель —
        // шкала заповнюється справа наліво (`from_left_to_right`).
        let right_to_left = !shell.conf.config().options.classic_progressbar && shell.active == Side::Right;
        let gauge = |done: u64, total: u64| {
            let columns = width.saturating_sub(6);
            // `gauge_len = cols - 7` — сім позицій під `] NNN%`.
            let bar = columns.saturating_sub(7);
            // `gauge_callback`: зроблене не більше за все.
            let done = done.min(total);
            let percent = (200 * done).checked_div(total).map_or(0, |p| p.div_ceil(2)) as usize;
            let filled = (2 * bar as u64 * done)
                .checked_div(total)
                .map_or(0, |f| f.div_ceil(2)) as usize;
            let (left, right) = if right_to_left { (bar - filled, filled) } else { (filled, bar - filled) };
            let (left_style, right_style) =
                if right_to_left { (theme.dialog, theme.gauge) } else { (theme.gauge, theme.dialog) };
            div()
                .flex()
                .child(shell.text(" ".repeat(3), theme.dialog, None))
                .child(shell.text("[".to_string(), theme.dialog, None))
                .child(shell.text(" ".repeat(left), left_style, None))
                .child(shell.text(" ".repeat(right), right_style, None))
                .child(shell.text(format!("] {percent:>3}%"), theme.dialog, None))
        };
        // `verbose` і кілька елементів: інакше — лише поточний файл
        // (`filegui.c:922`); шкала всієї операції — ще й з `compute_totals`.
        let verbose = shell.conf.config().options.verbose && op.multi;
        let totals = verbose && shell.conf.config().options.compute_totals;
        let elapsed = op.started.elapsed().as_secs_f64();
        let file_elapsed = op.file_started.elapsed().as_secs_f64();
        let file_bps = bps(op.file_done, file_elapsed);
        let total_bps = bps(op.bytes_done, elapsed);
        let mut file_line = eta_text(op.file_bytes - op.file_done.min(op.file_bytes), file_bps, false);
        if let Some(speed) = bps_text(file_bps)
            && !file_line.is_empty()
        {
            file_line.push_str(&format!(" ({speed})"));
        }
        let mut time = format!("Time: {}", frmt_time(elapsed));
        let total_eta =
            eta_text(op.bytes_total - op.bytes_done.min(op.bytes_total), total_bps, true);
        if !total_eta.is_empty() {
            time.push(' ');
            time.push_str(&total_eta);
        }
        if let Some(speed) = bps_text(total_bps) {
            time.push_str(&format!(" ({speed})"));
        }
        let total_line = format!(
            " Total: {} / {} ",
            mc_panel::size_trunc(op.bytes_done, 5).trim(),
            mc_panel::size_trunc(op.bytes_total, 5).trim()
        );
        let body = div()
            .flex()
            .flex_col()
            .child(line("Source".into()))
            .child(line(op.current.clone()))
            .child(line("Target".into()))
            .child(line(op.target.clone()))
            .child(gauge(op.file_done, op.file_bytes))
            .child(line(file_line))
            // Напис усередині лінії — це `hline_set_textv` MC.
            .when(verbose, |el| {
                el.child(hline_with_text(&total_line, width, theme.dialog, &shell.metrics))
            })
            .when(totals, |el| el.child(gauge(op.bytes_done, op.bytes_total)))
            .when(verbose, |el| {
                el.child(line(format!("Files processed: {} / {}", op.done, op.total)))
                    .child(line(time))
            })
            .child(separator(width, theme.dialog, &shell.metrics))
            .child(rcx.button_row(&[P_SKIP, P_SUSPEND, P_ABORT], width, &theme))
            .into_any_element();
        crate::dialog::DialogView::new(op.kind.title(), width, body).at(crate::dialog::Place::Center).keyed((verbose, totals))
    }

    /// Esc чи Abort — операцію перервати (I-12.15); зняття ззовні її не
    /// скасовує.
    fn finish(self: Box<Self>, end: crate::dialog::DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        if end == crate::dialog::DialogEnd::Cancelled {
            shell.press_operation(self.key, P_ABORT, cx);
        }
    }

    crate::dialog::dialog_any!();
}

/// Рамка діалогу (`mc_widget::dialog`) — для каркаса діалогів.
pub(crate) fn dialog_frame(title: &str, width: usize, style: mc_theme::Style, title_style: mc_theme::Style, shadow: mc_theme::Style, metrics: &mc_text::TextMetrics, body: AnyElement) -> AnyElement {
    dialog(title, width, style, title_style, shadow, metrics, body)
}

/// `file_frmt_time` (`filegui.c:323`): `%d:%02d:%02d`.
fn frmt_time(seconds: f64) -> String {
    let s = seconds.max(0.) as u64;
    format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

/// Швидкість у байтах за секунду за час, що минув.
fn bps(bytes: u64, elapsed: f64) -> f64 {
    if elapsed > 0. {
        bytes as f64 / elapsed
    } else {
        0.
    }
}

/// `file_eta_prepare_for_show` (`filegui.c:336`). Порожньо, поки лишилося
/// менше півсекунди і не вимагають показувати завжди.
fn eta_text(remaining: u64, speed: f64, always_show: bool) -> String {
    if speed <= 0. {
        return String::new();
    }
    let mut seconds = remaining as f64 / speed;
    if seconds <= 0.5 {
        if !always_show {
            return String::new();
        }
        seconds = 1.;
    }
    format!("ETA {}", frmt_time(seconds))
}

/// `file_bps_prepare_for_show` (`filegui.c:367`).
fn bps_text(speed: f64) -> Option<String> {
    let bps = speed as u64;
    if bps > 1024 * 1024 {
        Some(format!("{:.2} MB/s", speed / (1024. * 1024.)))
    } else if bps > 1024 {
        Some(format!("{:.2} KB/s", speed / 1024.))
    } else if bps > 1 {
        Some(format!("{bps} B/s"))
    } else {
        None
    }
}

/// Кнопки запиту на видалення: звичайні, без `<>` (`NORMAL_BUTTON`).
pub(crate) const QUERY_YES_NO: [&str; 2] = ["&Yes", "&No"];
/// Текст запитання `dview_ok_to_exit`.
pub(crate) const DIFF_QUIT: &str = "File(s) was modified. Save with exit?";
pub(crate) const QUERY_YES_NO_CANCEL: [&str; 3] = ["&Yes", "&No", "&Cancel"];
/// `real_do_file_error` з `allow_retry` (`file.c:942`).
pub(crate) const QUERY_ERROR: [&str; 4] = ["&Ignore", "Ignore a&ll", "&Retry", "&Abort"];

/// Ширина вмісту `input_dialog` (`wtools.c`): діалог `COLS / 2`, розширений
/// під підпис, мінус рамки.
pub(crate) fn input_dialog_width(label: &str, columns: usize) -> usize {
    (columns / 2).max(mc_text::display_width(label) + 6) - 6
}

/// Ширина кнопки `[ Label ]`.
fn query_button_width(label: &str) -> usize {
    mc_text::display_width(&mc_text::strip_hotkey(label)) + 4
}

/// Ширина вмісту `query_dialog` (`wtools.c:272`): діалог — `6 + max (кнопки,
/// заголовок, текст)`, вміст на 6 вужчий.
pub(crate) fn query_width(title: &str, text: &str, buttons: &[&str]) -> usize {
    let buttons: usize = buttons.iter().map(|b| query_button_width(b) + 1).sum();
    let text = text.lines().map(mc_text::display_width).max().unwrap_or(0);
    buttons.max(mc_text::display_width(title)).max(text)
}

/// Висота списків Chown: `GH - 2` рядків вмісту.
pub(crate) const CHOWN_ROWS: usize = 10;

/// Перший видимий рядок після зміни виділення — `listbox_set_current`
/// (`listbox.c:657`): вікно зсувається якнайменше, щоб виділене було видно.
pub(crate) fn listbox_top(top: usize, selected: usize, rows: usize) -> usize {
    if selected < top {
        selected
    } else if selected >= top + rows {
        selected + 1 - rows
    } else {
        top
    }
}

