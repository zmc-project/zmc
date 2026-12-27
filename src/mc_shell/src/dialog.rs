//! Діалог — один об'єкт (bigjob entities EN-12): стан, клавіші, дії keymap,
//! миша, малювання й відповідь живуть у ньому, а не в переліках за видом.
//!
//! Каркас позичає діалог зі стека модалок (на те саме місце), дає йому
//! читання вікна й чергу відкладених дій (`DialogCx`), малює його з мишею за
//! квитком (`RenderCx`) і, коли він скінчився, знімає й кличе `finish` —
//! діалог сам знає свою відповідь і продовження. Зняти діалог ззовні можна
//! лише `McShell::dismiss` — кінець `Dismissed`, не скасування людиною.

use std::any::Any;

use super::*;
use crate::dialog_base::{BaseState, Escape, Widget, WidgetId, WidgetKind};
use crate::modals::Ticket;

/// Що діалог зробив із клавішею чи дією.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DialogKey {
    /// Взяв: далі нікому.
    Taken,
    /// Не своє: далі загальний розбір (поле у фокусі, дія вікна).
    Pass,
    /// Скінчився з відповіддю.
    Done,
    /// Скасовано.
    Cancelled,
}

/// Як скінчився діалог — аргумент `finish`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DialogEnd {
    /// Відповідь.
    Done,
    /// Скасовано людиною: Esc, кнопка скасування.
    Cancelled,
    /// Знято ззовні (`McShell::dismiss`): кінець запиту, скидання сесії,
    /// повтор питання (SPEC transitions TS-1.5). Хто питав, відповіді не
    /// отримує; для решти діалогів це те саме скасування.
    Dismissed,
}

pub(crate) type After = Box<dyn FnOnce(&mut McShell, &mut Window, &mut Context<McShell>)>;

/// Що діалог бачить під час виклику: вікно — читанням, зміни вікна — чергою
/// відкладених дій, що виконуються після повернення діалогу на місце.
pub(crate) struct DialogCx<'a> {
    pub shell: &'a McShell,
    pub rows: usize,
    pub ticket: Ticket,
    after: Vec<After>,
    /// Фокус і курсор груп бази (DB-1.3).
    pub base: BaseState,
}

impl DialogCx<'_> {
    pub(crate) fn after(&mut self, f: impl FnOnce(&mut McShell, &mut Window, &mut Context<McShell>) + 'static) {
        self.after.push(Box::new(f));
    }

    /// Віджет у фокусі.
    pub(crate) fn focus(&self) -> Option<WidgetId> {
        self.base.focus
    }

    pub(crate) fn set_focus(&mut self, id: WidgetId) {
        self.base.focus = Some(id);
    }
}

/// Де стоїть діалог.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Place {
    /// `WPOS_CENTER`.
    Center,
    /// `WPOS_TRYUP`: quick-діалоги й списки — на два рядки вище центру.
    TryUp,
    /// Запитання й повідомлення (`query_default_callback`): висота разом з
    /// рамкою наперед відома.
    Query(usize),
    /// Знакомісце лівого верхнього кута.
    At(usize, usize),
    /// Готовий елемент на весь екран: каркас лише кладе його.
    Whole,
}

/// Діалог намальований: заголовок, ширина вмісту, червоний чи ні, вміст і
/// місце. `height_key` — те, від чого ще залежить висота за тих самих
/// заголовка й ширини (рядки тексту, кількість кнопок).
pub(crate) struct DialogView {
    pub title: String,
    pub width: usize,
    pub error: bool,
    pub body: AnyElement,
    pub place: Place,
    pub height_key: u64,
    /// Те, що малюється поверх діалогу (список Advanced chown).
    pub popup: Option<AnyElement>,
}

impl DialogView {
    pub(crate) fn new(title: impl Into<String>, width: usize, body: AnyElement) -> Self {
        Self { title: title.into(), width, error: false, body, place: Place::TryUp, height_key: 0, popup: None }
    }

    pub(crate) fn at(mut self, place: Place) -> Self {
        self.place = place;
        self
    }

    pub(crate) fn error(mut self, error: bool) -> Self {
        self.error = error;
        self
    }

    pub(crate) fn keyed(mut self, key: impl std::hash::Hash) -> Self {
        use std::hash::Hasher as _;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        key.hash(&mut hasher);
        self.height_key = hasher.finish();
        self
    }
}

/// Що діалог бачить, коли малюється: вікно (незмінно), розмір, шар і свій
/// квиток — для миші.
pub(crate) struct RenderCx<'a> {
    pub shell: &'a McShell,
    pub columns: usize,
    pub rows: usize,
    pub layer: crate::modal::Layer,
    pub ticket: Ticket,
    /// Опис віджетів і стан бази — для помічників малювання (DB-4.1).
    pub widgets: Vec<Widget>,
    pub base: BaseState,
}

impl RenderCx<'_> {
    /// Віджет `id` у фокусі.
    pub(crate) fn focused(&self, id: WidgetId) -> bool {
        self.base.focus == Some(id)
    }

    fn widget(&self, id: WidgetId) -> Option<&Widget> {
        crate::dialog_base::find(&self.widgets, id)
    }

    /// Клік по віджету `id` — у базу (DB-5.1): фокус і та сама дія, що й
    /// гаряча літера; `item` — пункт групи; у полі — ще й курсор на знак.
    fn clickable(&self, element: impl IntoElement, id: WidgetId, item: Option<usize>) -> AnyElement {
        let (this, ticket) = (self.shell.this.clone(), self.ticket);
        // Протягування в полі — позначене; жест розпізнає вікно (I-4.17e).
        let field = self.widget(id).is_some_and(|widget| widget.kind == WidgetKind::Field);
        let select = field.then(|| crate::selection::SelectTarget::Field(ticket, id).tag());
        mc_widget::on_cell_select(
            element,
            &self.shell.metrics,
            move |column, _, _, window, cx| {
                this.update(cx, |shell, cx| {
                    shell.with_dialog(ticket, window, cx, move |dialog, dcx| base_click(dialog, dcx, id, item, column));
                })
                .ok();
            },
            select,
        )
    }

    /// Кнопка `id` з опису: підпис, типова, фокус — з бази.
    pub(crate) fn button(&self, id: WidgetId, theme: &Theme) -> AnyElement {
        let (label, default) = self.widget(id).map_or(("", false), Widget::button_face);
        let face = mc_widget::button(label, default, self.focused(id), theme, &self.shell.metrics);
        self.clickable(face, id, None)
    }

    /// Вузька кнопка `[<]` (`NARROW_BUTTON`); недоступна — сіра й без кліку.
    pub(crate) fn narrow_button(&self, id: WidgetId, theme: &Theme) -> AnyElement {
        let Some(widget) = self.widget(id) else { return div().into_any_element() };
        if !widget.enabled {
            return self.text(format!("[{}]", mc_text::strip_hotkey(&widget.label)), theme.disabled, None);
        }
        let (style, hot) = if self.focused(id) { (theme.dialog_focus, theme.dialog_hotkey_focus) } else { (theme.dialog, theme.dialog_hotkey) };
        self.clickable(mc_widget::hotkey_text("[", &widget.label, "]", style, hot, self.metrics()), id, None)
    }

    /// Ряд кнопок через одне знакомісце з колонки вмісту `x`
    /// (`button_row_at`).
    pub(crate) fn button_row_at(&self, ids: &[WidgetId], x: usize, theme: &Theme) -> AnyElement {
        let metrics = &self.shell.metrics;
        let mut row = div().flex().flex_none().child(div().flex_none().w(metrics.width_of(x)));
        for (index, id) in ids.iter().enumerate() {
            if index > 0 {
                row = row.child(div().flex_none().w(metrics.cell_width));
            }
            row = row.child(self.button(*id, theme));
        }
        row.into_any_element()
    }

    /// Ширина ряду кнопок `ids` (`buttons_width`).
    pub(crate) fn buttons_width(&self, ids: &[WidgetId]) -> usize {
        let faces: Vec<(&str, bool)> = ids.iter().filter_map(|id| self.widget(*id)).map(Widget::button_face).collect();
        mc_widget::buttons_width(&faces)
    }

    /// Ряд кнопок по центру вмісту шириною `content` (`button_row`).
    pub(crate) fn button_row(&self, ids: &[WidgetId], content: usize, theme: &Theme) -> AnyElement {
        let x = ((content + 6).saturating_sub(self.buttons_width(ids)) / 2).saturating_sub(3);
        self.button_row_at(ids, x, theme)
    }

    /// Прапорець `id`; недоступний — сірим і без кліку.
    pub(crate) fn checkbox(&self, id: WidgetId, checked: bool, theme: &Theme) -> AnyElement {
        let Some(widget) = self.widget(id) else { return div().into_any_element() };
        if !widget.enabled {
            return mc_widget::checkbox_disabled(&widget.label, checked, theme, &self.shell.metrics);
        }
        let element = mc_widget::checkbox(&widget.label, checked, self.focused(id), theme, &self.shell.metrics);
        self.clickable(element, id, None)
    }

    /// Пункт `item` групи `id` (`radio_callback`): курсор групи — з бази.
    pub(crate) fn radio_item(&self, id: WidgetId, item: usize, width: usize, theme: &Theme) -> AnyElement {
        let Some(widget) = self.widget(id) else { return div().into_any_element() };
        let WidgetKind::Radio { items, selected } = &widget.kind else { return div().into_any_element() };
        let label = items.get(item).map_or("", |label| label.as_ref());
        let focused = self.focused(id) && self.base.radio_pos(widget) == item;
        let element = mc_widget::radio_item(label, *selected == item, focused, width, theme, &self.shell.metrics);
        self.clickable(element, id, Some(item))
    }

    /// Поле `id` шириною `width`: курсор і підсвітка незміненого тексту —
    /// лише з фокусом, як у MC; клік — фокус і курсор на знак під мишею.
    pub(crate) fn field(&self, id: WidgetId, input: &Input, width: usize, theme: &Theme) -> AnyElement {
        let enabled = self.widget(id).is_none_or(|widget| widget.enabled);
        let focused = enabled && self.focused(id);
        // Недоступне поле — сірим (`widget_disable`).
        let style = if !enabled {
            theme.disabled
        } else if focused {
            input.style(theme)
        } else {
            theme.input
        };
        self.input(input.render_field(style, self.metrics(), width, focused), id)
    }

    /// Поле `id` мишею: фокус і курсор на знак під мишею
    /// (`input_mouse_callback`).
    pub(crate) fn input(&self, element: impl IntoElement, id: WidgetId) -> AnyElement {
        self.clickable(element, id, None)
    }

    /// Тіло `query_dialog`, кнопки — віджети `ids`: текст блоком по центру,
    /// лінія, кнопки через одне знакомісце з `x = (cols - win_width - 2)/2 + 2`.
    pub(crate) fn query_body(&self, text: &str, width: usize, ids: &[WidgetId], theme: &Theme) -> AnyElement {
        let m = self.metrics();
        let block = text.lines().map(mc_text::display_width).max().unwrap_or(0);
        let indent = ((width + 6).saturating_sub(block) / 2).saturating_sub(3);
        let mut body = div().flex().flex_col();
        for line in text.lines() {
            body = body.child(self.text(pad_right(&format!("{}{line}", " ".repeat(indent)), width), theme.dialog, Some(width)));
        }
        if !ids.is_empty() {
            let win_width: usize = ids.iter().filter_map(|id| self.widget(*id)).map(|widget| mc_widget::button_width(&widget.label, false) + 1).sum();
            let x = ((width + 6).saturating_sub(win_width + 2) / 2 + 2).saturating_sub(3);
            let mut row = div().flex().gap(m.cell_width).child(div().flex_none().w(m.width_of(x.saturating_sub(1))));
            for id in ids {
                row = row.child(self.button(*id, theme));
            }
            body = body.child(separator(width, theme.dialog, m)).child(row);
        }
        body.into_any_element()
    }

    pub(crate) fn metrics(&self) -> &mc_text::TextMetrics {
        &self.shell.metrics
    }

    /// Тема діалогу: червона — для помилок (`D_ERROR`).
    pub(crate) fn theme(&self, error: bool) -> Theme {
        if error { self.shell.theme.for_error() } else { self.shell.theme.clone() }
    }

    pub(crate) fn text(&self, text: String, style: mc_theme::Style, width: Option<usize>) -> AnyElement {
        self.shell.text(text, style, width)
    }

    /// Рядок списку, намальованого не `listbox_rows`: вибрати; подвійний
    /// клік — дія списку.
    pub(crate) fn row(&self, element: impl IntoElement, index: usize) -> AnyElement {
        let (this, ticket) = (self.shell.this.clone(), self.ticket);
        div()
            .flex_none()
            .child(element)
            .on_mouse_down(gpui::MouseButton::Left, move |event, window, cx| {
                let clicks = event.click_count;
                this.update(cx, |shell, cx| {
                    shell.with_dialog(ticket, window, cx, move |dialog, dcx| dialog.click_row(index, clicks, dcx));
                })
                .ok();
            })
            .into_any_element()
    }

    /// Віджет, якому важить колонка кліку (кнопки прав Advanced chown):
    /// частина `part` і колонка від його лівого краю.
    pub(crate) fn at(&self, element: impl IntoElement, part: usize) -> AnyElement {
        let (this, ticket) = (self.shell.this.clone(), self.ticket);
        mc_widget::on_cell_down(element, &self.shell.metrics, move |column, _, _, window, cx| {
            this.update(cx, |shell, cx| {
                shell.with_dialog(ticket, window, cx, move |dialog, dcx| dialog.click_at(part, column, dcx));
            })
            .ok();
        })
    }

    /// Колесо над списком (`listbox_mouse_callback`): рядок угору чи вниз.
    pub(crate) fn wheel(&self, element: impl IntoElement, part: usize) -> AnyElement {
        let (this, ticket) = (self.shell.this.clone(), self.ticket);
        div()
            .flex_none()
            .child(element)
            .on_scroll_wheel(move |event: &ScrollWheelEvent, window, cx| {
                let lines = event.delta.pixel_delta(px(20.)).y / px(20.);
                if lines == 0. {
                    return;
                }
                let up = lines > 0.;
                this.update(cx, |shell, cx| {
                    shell.with_dialog(ticket, window, cx, move |dialog, dcx| dialog.wheel(part, up, dcx));
                })
                .ok();
            })
            .into_any_element()
    }
}

/// Модальний діалог.
pub(crate) trait Dialog: Any {
    /// Ім'я діалогу в журналі ходів (P-4.4a) — ім'я його типу.
    fn journal_name(&self) -> &'static str {
        let name = std::any::type_name::<Self>();
        name.rsplit("::").next().unwrap_or(name)
    }

    /// Контекст keymap (таблиця `KEY_CONTEXTS`).
    fn context(&self) -> &'static str {
        "dialog"
    }

    /// Клавіша, що не стала дією keymap.
    fn key(&mut self, _key: &gpui::Keystroke, _cx: &mut DialogCx) -> DialogKey {
        DialogKey::Pass
    }

    /// Клавіша списку `list`, що у фокусі (`WListbox`, archReview261122 П4):
    /// база кличе її лише тоді, тож діалогові не треба перевіряти фокус, а
    /// клавіші руху на кнопках і в полях списку не дістаються.
    fn list_key(&mut self, _list: WidgetId, _key: &gpui::Keystroke, _cx: &mut DialogCx) -> DialogKey {
        DialogKey::Pass
    }

    /// Дія keymap, палітри чи `zmc-cmd`, якої не взяла база (DB-2.2);
    /// `Pass` — далі дії вікна.
    fn action(&mut self, _action: &dyn gpui::Action, _cx: &mut DialogCx) -> DialogKey {
        DialogKey::Pass
    }

    /// Рядок списку мишею; `clicks` — 2 і більше — подвійний.
    fn click_row(&mut self, _index: usize, _clicks: usize, _cx: &mut DialogCx) -> DialogKey {
        DialogKey::Pass
    }

    /// Клік у частину `part` діалогу на колонці `column`.
    fn click_at(&mut self, _part: usize, _column: usize, _cx: &mut DialogCx) -> DialogKey {
        DialogKey::Pass
    }

    /// Колесо над списком `part`.
    fn wheel(&mut self, _part: usize, _up: bool, _cx: &mut DialogCx) -> DialogKey {
        DialogKey::Taken
    }

    /// Набір іде в Prompt під діалогом (список доповнення, SH-7.3): курсор
    /// лишається в Prompt.
    fn types_into_prompt(&self) -> bool {
        false
    }

    /// Поля з історією: на `Done` — в історію, на скасування — ні.
    fn fields(&self) -> Vec<&Input> {
        Vec::new()
    }

    /// Віджети, що беруть фокус, у порядку обходу (DB-1.1). Порожній опис —
    /// діалог бере всі клавіші сам (Insert literal, `rawkey`).
    fn widgets(&self) -> Vec<Widget> {
        Vec::new()
    }

    /// Віджет, на якому фокус при показі; `None` — перший доступний.
    fn initial_focus(&self) -> Option<WidgetId> {
        None
    }

    /// Поле-віджет `id`.
    fn field(&mut self, _id: WidgetId) -> Option<&mut Input> {
        None
    }

    /// Натиснуто кнопку `id`. `Pass` — як велить опис: кнопка скасування —
    /// `Cancelled`, решта — `Done`, а `closes = false` — `Taken`. Кнопка, чия
    /// дія не вдалась, повертає `Taken`: діалог лишається. Кнопку скасування
    /// база закриває з `Cancelled`, що б тут не повернулось.
    fn pressed(&mut self, _id: WidgetId, _cx: &mut DialogCx) -> DialogKey {
        DialogKey::Pass
    }

    /// Прапорець `id` перемкнуто.
    fn toggled(&mut self, _id: WidgetId, _cx: &mut DialogCx) {}

    /// У групі `id` вибрано пункт `item`.
    fn chosen(&mut self, _id: WidgetId, _item: usize, _cx: &mut DialogCx) {}

    /// Esc (DB-3.1): типово — закрити кнопкою скасування. Без контексту:
    /// що робить скасування, вирішує `finish(Cancelled)`.
    fn escape(&mut self) -> Escape {
        Escape::Close
    }

    fn render(&self, rcx: &RenderCx) -> DialogView;

    /// Діалог знято: `Done` — відповідь, `Cancelled` — скасування людиною,
    /// `Dismissed` — знято ззовні.
    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>);

    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

/// Дія, яку бере лише діалог (`[conflict]`, `[operror]` тощо) чи
/// екран-об'єкт (Diff): без них — нічого.
pub(crate) fn dialog_only<A>(_: &mut McShell, _: &A, _: &mut Window, _: &mut Context<McShell>) {}

/// Поле у фокусі (вставка, голос, `zmc-cmd`, Alt-h) — поле-віджет у фокусі.
pub(crate) fn current_field(dialog: &mut dyn Dialog, focus: Option<WidgetId>) -> Option<&mut Input> {
    let widgets = dialog.widgets();
    let id = focus.filter(|id| crate::dialog_base::find(&widgets, *id).is_some_and(|widget| widget.kind == WidgetKind::Field))?;
    dialog.field(id)
}

/// Стан бази для щойно показаного діалогу.
pub(crate) fn initial_base(dialog: &dyn Dialog) -> BaseState {
    let widgets = dialog.widgets();
    BaseState { focus: crate::dialog_base::settle(&widgets, None, dialog.initial_focus()), radio: Vec::new() }
}

/// Кнопка `id` натиснута (DB-1.2): кнопка скасування закриває завжди.
fn base_press(dialog: &mut dyn Dialog, widgets: &[Widget], id: WidgetId, cx: &mut DialogCx) -> DialogKey {
    let Some(widget) = crate::dialog_base::find(widgets, id) else { return DialogKey::Pass };
    if !widget.enabled {
        return DialogKey::Taken;
    }
    cx.base.focus = Some(id);
    let result = dialog.pressed(id, cx);
    match widget.kind {
        WidgetKind::Button { cancel: true, .. } => DialogKey::Cancelled,
        WidgetKind::Button { closes, .. } if result == DialogKey::Pass => {
            if closes {
                DialogKey::Done
            } else {
                DialogKey::Taken
            }
        }
        _ => result,
    }
}

/// Віджет `id` гарячою літерою чи кліком (DB-2.3 п. 2): фокус і дія —
/// кнопка натискається, прапорець перемикається, пункт групи вибирається.
fn base_activate(dialog: &mut dyn Dialog, widgets: &[Widget], id: WidgetId, item: Option<usize>, cx: &mut DialogCx) -> DialogKey {
    let Some(widget) = crate::dialog_base::find(widgets, id) else { return DialogKey::Pass };
    if !widget.enabled {
        return DialogKey::Taken;
    }
    cx.base.focus = Some(id);
    match widget.kind {
        WidgetKind::Button { .. } => base_press(dialog, widgets, id, cx),
        WidgetKind::Check => {
            dialog.toggled(id, cx);
            DialogKey::Taken
        }
        WidgetKind::Radio { .. } => {
            if let Some(item) = item {
                cx.base.set_radio_pos(id, item);
                dialog.chosen(id, item, cx);
            }
            DialogKey::Taken
        }
        WidgetKind::Field | WidgetKind::List | WidgetKind::Own => DialogKey::Taken,
    }
}

/// Esc (DB-3.1): вкладений рівень — `Back`, інакше кнопка скасування й
/// `Cancelled`.
fn base_escape(dialog: &mut dyn Dialog, widgets: &[Widget], cx: &mut DialogCx) -> DialogKey {
    match dialog.escape() {
        Escape::Back(focus) => {
            if let Some(id) = focus {
                cx.base.focus = Some(id);
            }
            DialogKey::Taken
        }
        Escape::Close => {
            if let Some(id) = crate::dialog_base::cancel_button(widgets) {
                cx.base.focus = Some(id);
                dialog.pressed(id, cx);
            }
            DialogKey::Cancelled
        }
    }
}

fn space() -> gpui::Keystroke {
    gpui::Keystroke { key: "space".into(), key_char: Some(" ".into()), ..Default::default() }
}

/// Дія keymap над діалогом на базі (DB-2.2).
fn base_action(dialog: &mut dyn Dialog, widgets: &[Widget], action: &dyn gpui::Action, cx: &mut DialogCx) -> DialogKey {
    let any = action.as_any();
    if any.is::<DialogCancel>() {
        return base_escape(dialog, widgets, cx);
    }
    let forward = any.is::<DialogNext>();
    if forward || any.is::<DialogPrev>() {
        let result = dialog.action(action, cx);
        if result != DialogKey::Pass {
            return result;
        }
        cx.base.focus = crate::dialog_base::step(widgets, cx.base.focus, forward);
        return DialogKey::Taken;
    }
    let focused = cx.base.focus.and_then(|id| crate::dialog_base::find(widgets, id)).cloned();
    if any.is::<DialogOk>() {
        match focused.as_ref().map(|widget| &widget.kind) {
            Some(WidgetKind::Button { .. }) => return base_press(dialog, widgets, focused.as_ref().map_or(0, |widget| widget.id), cx),
            Some(WidgetKind::List | WidgetKind::Own) => {
                let result = dialog.action(action, cx);
                if result != DialogKey::Pass {
                    return result;
                }
            }
            _ => {}
        }
        // Enter натискає типову кнопку, не переносячи на неї фокуса: дія, що
        // не вдалась (повідомлення, діалог лишається), лишає людину в полі,
        // де вона була (R-256).
        return match crate::dialog_base::default_button(widgets) {
            Some(id) => {
                let before = cx.base.focus;
                let result = base_press(dialog, widgets, id, cx);
                if result == DialogKey::Taken {
                    cx.base.focus = before;
                }
                result
            }
            None => DialogKey::Done,
        };
    }
    if any.is::<DialogToggle>() {
        let Some(widget) = focused else { return DialogKey::Pass };
        return match widget.kind {
            WidgetKind::Field => {
                if let Some(input) = dialog.field(widget.id) {
                    input.handle_key(&space());
                }
                DialogKey::Taken
            }
            WidgetKind::Check => base_activate(dialog, widgets, widget.id, None, cx),
            WidgetKind::Radio { .. } => {
                let item = cx.base.radio_pos(&widget);
                base_activate(dialog, widgets, widget.id, Some(item), cx)
            }
            WidgetKind::Button { .. } => base_press(dialog, widgets, widget.id, cx),
            WidgetKind::List | WidgetKind::Own => match dialog.action(action, cx) {
                // Список, що приймає набір, отримує пробіл знаком (DB-2.2).
                DialogKey::Pass => dialog.key(&space(), cx),
                taken => taken,
            },
        };
    }
    dialog.action(action, cx)
}

/// Клавіша без дії над діалогом на базі (DB-2.3), порядок `dlg_key_event`.
fn base_key(dialog: &mut dyn Dialog, widgets: &[Widget], keystroke: &gpui::Keystroke, cx: &mut DialogCx) -> DialogKey {
    let focused = cx.base.focus.and_then(|id| crate::dialog_base::find(widgets, id)).cloned();
    let kind = focused.as_ref().map(|widget| &widget.kind);
    // 1. Список чи власний віджет у фокусі — першим.
    let owns_keys = matches!(kind, Some(WidgetKind::List | WidgetKind::Own));
    if let (Some(WidgetKind::List), Some(widget)) = (kind, focused.as_ref()) {
        let result = dialog.list_key(widget.id, keystroke, cx);
        if result != DialogKey::Pass {
            return result;
        }
    }
    if owns_keys {
        let result = dialog.key(keystroke, cx);
        if result != DialogKey::Pass {
            return result;
        }
    }
    // 2. Гарячі літери.
    let in_field = matches!(kind, Some(WidgetKind::Field));
    if let Some(ch) = crate::dialog_base::hotkey_char(keystroke, in_field)
        && let Some((id, item)) = crate::dialog_base::hotkey(widgets, cx.base.focus, ch)
    {
        return base_activate(dialog, widgets, id, item, cx);
    }
    // 3. Поле у фокусі.
    if let Some(widget) = focused.as_ref().filter(|_| in_field)
        && dialog.field(widget.id).is_some_and(|input| input.handle_key(keystroke))
    {
        return DialogKey::Taken;
    }
    // 4. Клавіші діалогу поза віджетами.
    if !owns_keys {
        let result = dialog.key(keystroke, cx);
        if result != DialogKey::Pass {
            return result;
        }
    }
    // 5. Стрілки: група бере свої, решта — фокус.
    let modifiers = &keystroke.modifiers;
    if modifiers.control || modifiers.alt || modifiers.shift || modifiers.platform {
        return DialogKey::Pass;
    }
    // На краю групи стрілка йде далі — до сусіднього віджета, як у MC
    // (`radio_callback` повертає `MSG_NOT_HANDLED`, R-259).
    if let Some(widget) = focused.as_ref()
        && let WidgetKind::Radio { items, .. } = &widget.kind
        && matches!(keystroke.key.as_str(), "up" | "down")
    {
        let pos = cx.base.radio_pos(widget);
        let up = keystroke.key == "up";
        let edge = if up { pos == 0 } else { pos + 1 >= items.len() };
        if !edge {
            cx.base.set_radio_pos(widget.id, if up { pos - 1 } else { pos + 1 });
            return DialogKey::Taken;
        }
    }
    match keystroke.key.as_str() {
        "up" | "left" => {
            cx.base.focus = crate::dialog_base::step(widgets, cx.base.focus, false);
            DialogKey::Taken
        }
        "down" | "right" => {
            cx.base.focus = crate::dialog_base::step(widgets, cx.base.focus, true);
            DialogKey::Taken
        }
        _ => DialogKey::Pass,
    }
}

/// Клік по віджету (DB-5.1).
/// Фокус — у поле `id`, як клік, але без руху курсора: протягування в полі
/// позначає там, де видно (MK-1.4). `false` — не поле чи недоступне.
pub(crate) fn focus_field(dialog: &mut dyn Dialog, cx: &mut DialogCx, id: WidgetId) -> bool {
    let widgets = dialog.widgets();
    let Some(widget) = crate::dialog_base::find(&widgets, id) else { return false };
    if widget.kind != WidgetKind::Field || !widget.enabled {
        return false;
    }
    cx.base.focus = Some(id);
    true
}

fn base_click(dialog: &mut dyn Dialog, cx: &mut DialogCx, id: WidgetId, item: Option<usize>, column: usize) -> DialogKey {
    let widgets = dialog.widgets();
    let Some(widget) = crate::dialog_base::find(&widgets, id) else { return DialogKey::Pass };
    if widget.kind == WidgetKind::Field {
        if widget.enabled {
            cx.base.focus = Some(id);
            if let Some(input) = dialog.field(id) {
                // Кнопка `[^]` — список історії, як Alt-h (`input_mouse_callback`,
                // R-158); інакше — курсор.
                if input.clicked_history_button(column) {
                    cx.after(|shell, window, cx| {
                        shell.field_history_list(window, cx);
                    });
                } else {
                    input.click(column);
                }
            }
        }
        return DialogKey::Taken;
    }
    base_activate(dialog, &widgets, id, item, cx)
}

/// `as_any` і `as_any_mut` діалогу.
macro_rules! dialog_any {
    () => {
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
            self
        }
    };
}
pub(crate) use dialog_any;

impl McShell {
    /// Показує діалог поверх усього; він належить світу (сесії вікна).
    pub(crate) fn show_dialog(&mut self, dialog: impl Dialog) -> Ticket {
        self.modals.show(Box::new(dialog))
    }

    /// Діалог вікна: зміна сесії його не знімає (SPEC transitions TS-2.2).
    pub(crate) fn show_window_dialog(&mut self, dialog: impl Dialog) -> Ticket {
        self.modals.show_window(Box::new(dialog))
    }

    /// Зняти діалог ззовні (квиток, скидання сесії, кінець запиту): кінець
    /// `Dismissed`, і що з ним робити, діалог вирішує сам.
    /// `false` — діалогу вже нема.
    pub(crate) fn dismiss(&mut self, ticket: Ticket, cx: &mut Context<Self>) -> bool {
        let Some(dialog) = self.modals.remove(ticket) else { return false };
        crate::moves::event(format!("dialog {} Dismissed", dialog.journal_name()));
        self.finish_later(dialog, DialogEnd::Dismissed, cx);
        true
    }

    /// `finish` — з вікном, якого в цьому виклику нема.
    fn finish_later(&mut self, dialog: Box<dyn Dialog>, end: DialogEnd, cx: &mut Context<Self>) {
        // Знята без вікна заглушка очікування (старт, `startup`) вікна не
        // просить: її кінець нічого не показує.
        if self.window_handle.is_none() && dialog.as_any().is::<crate::messages::WaitDialog>() {
            return;
        }
        self.with_window(move |this, window, cx| {
            dialog.finish(end, this, window, cx);
            cx.notify();
        }, cx);
    }

    /// Виклик діалогу `ticket`: позичити зі стека, викликати, повернути на те
    /// саме місце, виконати відкладене й, якщо діалог скінчився, зняти його.
    /// `None` — діалогу з цим квитком нема.
    pub(crate) fn with_dialog(
        &mut self,
        ticket: Ticket,
        window: &mut Window,
        cx: &mut Context<Self>,
        call: impl FnOnce(&mut dyn Dialog, &mut DialogCx) -> DialogKey,
    ) -> Option<DialogKey> {
        let mut dialog = self.modals.borrow(ticket)?;
        let mut base = self.modals.base(ticket).cloned().unwrap_or_default();
        base.focus = crate::dialog_base::settle(&dialog.widgets(), base.focus, dialog.initial_focus());
        let mut dcx = DialogCx {
            shell: self,
            rows: self.screen_rows(window),
            ticket,
            after: Vec::new(),
            base,
        };
        let result = call(&mut *dialog, &mut dcx);
        let after = std::mem::take(&mut dcx.after);
        let base = std::mem::take(&mut dcx.base);
        match result {
            DialogKey::Done | DialogKey::Cancelled => {
                self.modals.remove(ticket);
                let end = if result == DialogKey::Done { DialogEnd::Done } else { DialogEnd::Cancelled };
                crate::moves::event(format!("dialog {} {end:?}", dialog.journal_name()));
                if end == DialogEnd::Done {
                    let mut values: Vec<(&'static str, String)> = dialog.fields().into_iter().filter_map(|input| input.history_entry()).collect();
                    // Діалог на базі без власного `fields` — усі поля-віджети.
                    if values.is_empty() {
                        let ids: Vec<WidgetId> = dialog.widgets().into_iter().filter(|widget| widget.kind == WidgetKind::Field).map(|widget| widget.id).collect();
                        for id in ids {
                            if let Some(entry) = dialog.field(id).and_then(|input| input.history_entry()) {
                                values.push(entry);
                            }
                        }
                    }
                    for (name, value) in values {
                        self.remember_field(name, value, cx);
                    }
                }
                for after in after {
                    after(self, window, cx);
                }
                dialog.finish(end, self, window, cx);
            }
            DialogKey::Taken | DialogKey::Pass => {
                self.modals.restore(ticket, dialog);
                self.modals.set_base(ticket, base);
                for after in after {
                    after(self, window, cx);
                }
            }
        }
        cx.notify();
        Some(result)
    }

    /// Верхній діалог, якщо це діалог-об'єкт.
    fn top_dialog(&self) -> Option<Ticket> {
        self.modals.top_ticket().filter(|ticket| self.modals.dialog(*ticket).is_some())
    }

    /// Дія над верхнім діалогом (`on_shell_action`): `true` — діалог її
    /// взяв.
    pub(crate) fn dialog_action(&mut self, action: &dyn gpui::Action, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.input_layer().top() == crate::input::InputLayer::Menu {
            return false;
        }
        // Перехід на інший бік вікна — справа вікна (O-1.7): діалог, що бере
        // всі дії підряд, його не затримує.
        let any = action.as_any();
        if any.is::<Shell>() || any.is::<ShowShell>() {
            return false;
        }
        let Some(ticket) = self.top_dialog() else { return false };
        let result = self.with_dialog(ticket, window, cx, |dialog, dcx| {
            let widgets = dialog.widgets();
            if widgets.is_empty() { dialog.action(action, dcx) } else { base_action(dialog, &widgets, action, dcx) }
        });
        !matches!(result, None | Some(DialogKey::Pass))
    }

    /// Клавіша над верхнім діалогом: спершу сам діалог, тоді поле у фокусі.
    /// `None` — верхній не діалог-об'єкт.
    pub(crate) fn dialog_key(&mut self, keystroke: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) -> Option<bool> {
        let ticket = self.top_dialog()?;
        // Діалог без віджетів (Insert literal, контекст `rawkey`) бере
        // клавіші сам.
        let result = self.with_dialog(ticket, window, cx, |dialog, dcx| {
            let widgets = dialog.widgets();
            if widgets.is_empty() { dialog.key(keystroke, dcx) } else { base_key(dialog, &widgets, keystroke, dcx) }
        });
        Some(!matches!(result, None | Some(DialogKey::Pass)))
    }

    /// Поле у фокусі діалогу `ticket` (вставка, вибір з історії поля).
    pub(crate) fn dialog_field(&mut self, ticket: Ticket) -> Option<&mut Input> {
        self.modals.current_field(ticket)
    }

    /// Рядок списку `listbox_rows` мишею.
    pub(crate) fn row_target(&mut self, target: u64, index: usize, clicks: usize, window: &mut Window, cx: &mut Context<Self>) {
        let ticket = Ticket::from_tag(target);
        self.with_dialog(ticket, window, cx, |dialog, dcx| dialog.click_row(index, clicks, dcx));
    }

    /// Діалог `ticket` на шарі `layer`: вміст малює сам діалог, рамку й місце
    /// — каркас.
    pub(crate) fn render_dialog(&self, dialog: &dyn Dialog, ticket: Ticket, columns: usize, screen_rows: usize, layer: crate::modal::Layer) -> AnyElement {
        let widgets = dialog.widgets();
        let mut base = self.modals.base(ticket).cloned().unwrap_or_default();
        base.focus = crate::dialog_base::settle(&widgets, base.focus, dialog.initial_focus());
        let rcx = RenderCx { shell: self, columns, rows: screen_rows, layer, ticket, widgets, base };
        let view = mc_widget::with_click_target(ticket.tag(), || dialog.render(&rcx));
        self.place_dialog(view, columns, screen_rows, layer)
    }

    /// Рамка й місце діалогу (`render_modal`).
    pub(crate) fn place_dialog(&self, view: DialogView, columns: usize, screen_rows: usize, layer: crate::modal::Layer) -> AnyElement {
        let screen = div().absolute().top_0().left_0().size_full().occlude();
        if view.place == Place::Whole {
            return screen.child(view.body).into_any_element();
        }
        let theme = if view.error { self.theme.for_error() } else { self.theme.clone() };
        let width = view.width;
        let dialog = crate::modal::dialog_frame(
            &view.title,
            width,
            if view.error { theme.error } else { theme.dialog },
            if view.error { theme.error_title } else { theme.dialog_title },
            theme.shadow,
            &self.metrics,
            view.body,
        );
        // Одне сховище висот на обидва шари: ключ від шару не залежить, тож
        // діалог, що опинився під новим, бере висоту, виміряну, коли він був
        // верхнім, і не зникає на кадр (R-291).
        let rows_cell = &self.modal_rows;
        let key = {
            use std::hash::{Hash as _, Hasher as _};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            (view.title.as_str(), width, view.height_key).hash(&mut hasher);
            hasher.finish()
        };
        let measured = rows_cell.clone();
        let line_height = self.metrics.line_height;
        let measure = gpui::canvas(
            move |bounds, window, _| {
                let rows = (bounds.size.height / line_height).round() as usize;
                let mut known = measured.borrow_mut();
                if known.get(&key) != Some(&rows) {
                    if known.len() > 256 {
                        known.clear();
                    }
                    known.insert(key, rows);
                    window.on_next_frame(|window, _| window.refresh());
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let dialog = div().relative().flex_none().child(dialog).child(measure).children(view.popup);
        let left = self.metrics.width_of(columns.saturating_sub(width + 6) / 2);
        let line_height = self.metrics.line_height;
        let at = move |x: Pixels, y: usize, dialog: Div| div().absolute().top_0().left_0().size_full().occlude().child(div().absolute().left(x).top(line_height * y as f32).child(dialog)).into_any_element();
        match view.place {
            Place::At(x, y) => at(self.metrics.width_of(x), y, dialog),
            Place::Query(rows) => {
                let top = if layer == crate::modal::Layer::Top && self.has_dialog_under() {
                    self.dialog_top.get() + 2
                } else {
                    (screen_rows / 3).saturating_sub(rows.saturating_sub(3) / 2)
                };
                let top = if top + rows < screen_rows / 2 || top > screen_rows / 2 { screen_rows.saturating_sub(rows) / 2 } else { top };
                at(left, top, dialog)
            }
            Place::Center | Place::TryUp | Place::Whole => match rows_cell.borrow().get(&key).copied() {
                Some(rows) if rows > 0 => {
                    let mut top = screen_rows.saturating_sub(rows) / 2;
                    if view.place == Place::TryUp {
                        if top > 3 {
                            top -= 2;
                        } else if top == 3 {
                            top = 2;
                        }
                    }
                    self.dialog_top.set(top);
                    at(left, top, dialog)
                }
                _ => screen.flex().items_center().justify_center().opacity(0.).child(dialog).into_any_element(),
            },
        }
    }
}

/// Перелік дій вікна (`McShell::shell_actions`) — один на два шляхи: клавіші
/// (`KeyActions`) і команди протоколу (`DirectAction`). Нова дія, додана в
/// перелік, дістається обом.
pub(crate) trait ShellActions {
    fn add<A: gpui::Action>(&mut self, handler: impl Fn(&mut McShell, &A, &mut Window, &mut Context<McShell>) + 'static);
}

/// Реєстрація дій вікна на корені екрана — шлях клавіші.
pub(crate) struct KeyActions<'a, 'b> {
    pub(crate) div: Option<gpui::Div>,
    pub(crate) cx: &'a mut Context<'b, McShell>,
}

impl ShellActions for KeyActions<'_, '_> {
    fn add<A: gpui::Action>(&mut self, handler: impl Fn(&mut McShell, &A, &mut Window, &mut Context<McShell>) + 'static) {
        let div = self.div.take().expect("корінь екрана лежить, поки реєструються дії");
        self.div = Some(div.on_action(on_shell_action(self.cx, handler)));
    }
}

/// Обробник дії `action` з переліку — напряму, без діалогу й екрана на виду.
struct DirectAction<'a, 'b> {
    action: &'a dyn gpui::Action,
    shell: &'a mut McShell,
    window: &'a mut Window,
    cx: &'a mut Context<'b, McShell>,
    handled: bool,
}

impl ShellActions for DirectAction<'_, '_> {
    fn add<A: gpui::Action>(&mut self, handler: impl Fn(&mut McShell, &A, &mut Window, &mut Context<McShell>) + 'static) {
        if self.handled {
            return;
        }
        if let Some(action) = self.action.as_any().downcast_ref::<A>() {
            self.handled = true;
            handler(self.shell, action, self.window, self.cx);
        }
    }
}

impl McShell {
    /// Ctl-r, що йде, приймається перед будь-якою дією, крім нового Ctl-r
    /// (SH-7.11): стрілки, Home, End, Tab під панелями — дії keymap, і без
    /// цього вони правили б прихований рядок.
    fn before_shell_action(&mut self, action: &dyn Any) {
        if action.downcast_ref::<PromptHistorySearch>().is_none() {
            self.prompt.search_accept();
        }
    }

    /// Команда протоколу (CI-2.5): обробник вікна з переліку дій — напряму.
    /// Діалогу на виду нема (виклик під ним — «зайнято», CI-2.6), а екран на
    /// виду такого виклику не бере: команди файлового менеджера — над
    /// панеллю, а для екранів у протоколі свої імена (CX-2.1). `false` — дії
    /// нема в переліку.
    pub(crate) fn invoke_shell_action(&mut self, action: &dyn gpui::Action, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.before_shell_action(action.as_any());
        // Прямий виклик протоколу — дія панелі, а не прокрутка переглядача на
        // виду (CI-2.5, R-164): рух курсора гортає лише клавіша екрана.
        let outer = std::mem::replace(&mut self.protocol_action, true);
        let mut direct = DirectAction { action, shell: self, window, cx, handled: false };
        Self::shell_actions(&mut direct);
        let handled = direct.handled;
        self.protocol_action = outer;
        handled
    }
}

/// Дія вікна з обгорткою діалогу (EN-12.1): на шарі модалки дію спершу
/// отримує верхній діалог, а `Pass` — обробник вікна. Усі дії вікна
/// реєструються нею (`KeyActions`): нова дія без обгортки до діалогу не
/// дійшла б.
fn on_shell_action<A: gpui::Action>(
    cx: &mut Context<McShell>,
    handler: impl Fn(&mut McShell, &A, &mut Window, &mut Context<McShell>) + 'static,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    cx.listener(move |this: &mut McShell, action: &A, window, cx| {
        this.before_shell_action(action as &dyn Any);
        if this.dialog_action(action, window, cx) || this.screen_action(action, window, cx) {
            return;
        }
        handler(this, action, window, cx);
    })
}
