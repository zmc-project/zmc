//! Діалоги з прапорців і радіо (`boxes.c`): лишився «Sort order». Діалоги
//! налаштувань MC замінені конф-файлами (DR-055). Фокус, пробіл і гарячі
//! літери веде база діалогу; значення застосовуються лише за OK.

use super::*;
use crate::dialog::DialogKey;
use crate::dialog_base::{Widget, WidgetId};

/// Який діалог.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChecksKind {
    /// `sort_box`: поле сортування активної панелі й три прапорці.
    Sort,
}

/// Віджети: група радіо, прапорці з `C_CHECK`, OK і Cancel.
const C_RADIO: WidgetId = 0;
const C_CHECK: WidgetId = 1;
const C_OK: WidgetId = 100;
const C_CANCEL: WidgetId = 101;

/// Прапорці `sort_box`.
const SORT: [&str; 3] = ["Executable &first", "Cas&e sensitive", "&Reverse"];

/// Радіо `sort_box` — сортовані поля (`panel_get_sortable_fields`).
fn sort_fields() -> &'static [&'static str] {
    static FIELDS: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    FIELDS.get_or_init(|| {
        mc_panel::SortField::ALL
            .iter()
            .map(|f| f.title_hotkey())
            .collect()
    })
}

impl ChecksKind {
    pub(crate) fn labels(self) -> &'static [&'static str] {
        match self {
            ChecksKind::Sort => &SORT,
        }
    }

    pub(crate) fn radio(self) -> &'static [&'static str] {
        match self {
            ChecksKind::Sort => sort_fields(),
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            ChecksKind::Sort => "Sort order",
        }
    }

    /// Ширина вмісту (`quick_dialog`: дві колонки по найширшому віджету).
    pub(crate) fn width(self) -> usize {
        match self {
            // Колонки по 20 (`Executable first` у прапорці), `2 * 20 + 7`.
            ChecksKind::Sort => 2 * 20 + 7 - 6,
        }
    }
}

impl McShell {
    pub(crate) fn open_checks(&mut self, kind: ChecksKind, side: Side) {
        let (values, radio) = match kind {
            ChecksKind::Sort => {
                let sort = self.list(side).sort;
                (vec![sort.exec_first, sort.case_sensitive, sort.reverse], mc_panel::SortField::ALL.iter().position(|f| *f == sort.field).unwrap_or(0))
            }
        };
        self.show_dialog(ChecksDialog { kind, side, values, radio, apply: false });
    }

    /// OK: значення в конфіг, потім те, що MC робить після діалогу.
    fn apply_checks(&mut self, kind: ChecksKind, side: Side, values: Vec<bool>, radio: usize) {
        match kind {
            ChecksKind::Sort => {
                let list = self.list_mut(side);
                list.sort.field = mc_panel::SortField::ALL[radio.min(8)];
                [list.sort.exec_first, list.sort.case_sensitive, list.sort.reverse] = values.try_into().unwrap_or_default();
                list.resort();
            }
        }
    }
}

/// Діалоги з прапорців (`confirm_box`, `panel_options_box`, `sort_box`):
/// значення застосовуються лише за OK, як у quick-діалозі.
pub(crate) struct ChecksDialog {
    kind: ChecksKind,
    /// Панель, якої стосується діалог («Sort order»).
    side: Side,
    values: Vec<bool>,
    /// Вибраний пункт радіо, якщо воно є.
    radio: usize,
    apply: bool,
}

impl crate::dialog::Dialog for ChecksDialog {
    fn context(&self) -> &'static str {
        "quick"
    }

    /// У «Sort order» радіо стоїть першим, далі прапорці (`sort_box`).
    fn widgets(&self) -> Vec<Widget> {
        let mut widgets = vec![Widget::radio(C_RADIO, self.kind.radio().iter().copied(), self.radio)];
        widgets.extend(self.kind.labels().iter().enumerate().map(|(i, label)| Widget::check(C_CHECK + i, *label)));
        widgets.extend([Widget::button(C_OK, "&OK").default(), Widget::button(C_CANCEL, "&Cancel").cancel()]);
        widgets
    }

    fn toggled(&mut self, id: WidgetId, _: &mut crate::dialog::DialogCx) {
        if let Some(value) = id.checked_sub(C_CHECK).and_then(|i| self.values.get_mut(i)) {
            *value = !*value;
        }
    }

    fn chosen(&mut self, _: WidgetId, item: usize, _: &mut crate::dialog::DialogCx) {
        self.radio = item;
    }

    fn pressed(&mut self, id: WidgetId, _: &mut crate::dialog::DialogCx) -> DialogKey {
        self.apply = id == C_OK;
        DialogKey::Pass
    }

    /// Тіло діалогу за розкладкою `quick_dialog`.
    fn render(&self, rcx: &crate::dialog::RenderCx) -> crate::dialog::DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let kind = self.kind;
        let width = kind.width().min(rcx.columns.saturating_sub(6)).max(20);
        let labels = kind.labels();
        let buttons = rcx.button_row(&[C_OK, C_CANCEL], width, &theme);
        let body = match kind {
            // `sort_box`: радіо полів ліворуч, прапорці з колонки 21.
            ChecksKind::Sort => {
                let fields = kind.radio();
                let radio_width = 4 + fields.iter().map(|l| mc_text::display_width(&mc_text::strip_hotkey(l))).max().unwrap_or(0);
                let mut left = div().flex().flex_col().w(m.width_of(21));
                for i in 0..fields.len() {
                    left = left.child(rcx.radio_item(C_RADIO, i, radio_width, &theme));
                }
                let mut right = div().flex().flex_col();
                for i in 0..labels.len() {
                    right = right.child(rcx.checkbox(C_CHECK + i, self.values[i], &theme));
                }
                div().flex().flex_col().child(div().flex().child(left).child(right)).child(separator(width, theme.dialog, m)).child(buttons).into_any_element()
            }
        };
        crate::dialog::DialogView::new(kind.title(), width, body)
    }

    fn finish(self: Box<Self>, end: crate::dialog::DialogEnd, shell: &mut McShell, _: &mut Window, _: &mut Context<McShell>) {
        if end == crate::dialog::DialogEnd::Done && self.apply {
            let ChecksDialog { kind, side, values, radio, .. } = *self;
            shell.apply_checks(kind, side, values, radio);
        }
    }

    crate::dialog::dialog_any!();
}
