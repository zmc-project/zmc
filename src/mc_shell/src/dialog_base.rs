//! База діалогу (bigjob dialog-base, DB-1…DB-3): опис віджетів і те, що з
//! ним робить база, — обхід фокуса, гарячі літери, типова кнопка й кнопка
//! скасування. Тут лише чиста логіка над описом; шлях клавіш і миші, що
//! кличе діалог, — у `dialog.rs`.
//!
//! Як у `WDialog` MC: віджети — у порядку додавання (`group.c:785`),
//! недоступні фокуса не беруть (`widget_is_focusable`), гаряча літера —
//! спершу поточному віджету, далі по колу (`group_handle_hotkey`,
//! `group.c:519`).

use gpui::SharedString;

/// Номер віджета, який дає діалог; стабільний між викликами.
pub(crate) type WidgetId = usize;

/// Вид віджета.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WidgetKind {
    /// Поле вводу: `Dialog::field(id)`.
    Field,
    Check,
    /// Група перемикачів — один віджет; гаряча літера — у кожного пункту.
    /// `selected` — вибраний пункт: з нього починає курсор групи.
    Radio {
        items: Vec<SharedString>,
        selected: usize,
    },
    /// Список: клавіші й рядки — діалогу.
    List,
    /// `default` — `DEFPUSH_BUTTON`; `cancel` — `B_CANCEL`, її натискає Esc;
    /// `closes = false` — кнопка діє й лишає діалог (callback MC, що
    /// повертає 0).
    Button {
        default: bool,
        cancel: bool,
        closes: bool,
    },
    /// Власний віджет діалогу (права Advanced chown): клавіші — діалогу.
    Own,
}

/// Віджет діалогу, що бере фокус.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Widget {
    pub id: WidgetId,
    pub kind: WidgetKind,
    /// Підпис з «&» гарячої літери; порожній — без літери.
    pub label: SharedString,
    /// Недоступний фокуса не бере й літерою не натискається.
    pub enabled: bool,
}

impl Widget {
    fn new(id: WidgetId, kind: WidgetKind, label: impl Into<SharedString>) -> Self {
        Self {
            id,
            kind,
            label: label.into(),
            enabled: true,
        }
    }

    pub(crate) fn field(id: WidgetId) -> Self {
        Self::new(id, WidgetKind::Field, "")
    }

    /// Поле з підписом, чия гаряча літера ставить у нього фокус.
    pub(crate) fn labeled_field(id: WidgetId, label: impl Into<SharedString>) -> Self {
        Self::new(id, WidgetKind::Field, label)
    }

    pub(crate) fn check(id: WidgetId, label: impl Into<SharedString>) -> Self {
        Self::new(id, WidgetKind::Check, label)
    }

    pub(crate) fn radio(
        id: WidgetId,
        items: impl IntoIterator<Item = impl Into<SharedString>>,
        selected: usize,
    ) -> Self {
        Self::new(
            id,
            WidgetKind::Radio {
                items: items.into_iter().map(Into::into).collect(),
                selected,
            },
            "",
        )
    }

    pub(crate) fn list(id: WidgetId) -> Self {
        Self::new(id, WidgetKind::List, "")
    }

    pub(crate) fn own(id: WidgetId) -> Self {
        Self::new(id, WidgetKind::Own, "")
    }

    pub(crate) fn button(id: WidgetId, label: impl Into<SharedString>) -> Self {
        Self::new(
            id,
            WidgetKind::Button {
                default: false,
                cancel: false,
                closes: true,
            },
            label,
        )
    }

    /// Типова кнопка (`[< >]`).
    pub(crate) fn default(mut self) -> Self {
        if let WidgetKind::Button { default, .. } = &mut self.kind {
            *default = true;
        }
        self
    }

    /// Кнопка скасування — її натискає Esc.
    pub(crate) fn cancel(mut self) -> Self {
        if let WidgetKind::Button { cancel, .. } = &mut self.kind {
            *cancel = true;
        }
        self
    }

    /// Кнопка, що діє й лишає діалог відкритим.
    pub(crate) fn stays(mut self) -> Self {
        if let WidgetKind::Button { closes, .. } = &mut self.kind {
            *closes = false;
        }
        self
    }

    pub(crate) fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Підпис кнопки (з `&`), типова чи ні.
    pub(crate) fn button_face(&self) -> (&str, bool) {
        match self.kind {
            WidgetKind::Button { default, .. } => (self.label.as_ref(), default),
            _ => (self.label.as_ref(), false),
        }
    }
}

/// Esc (DB-3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Escape {
    /// Натиснути кнопку скасування; нема — `Cancelled`.
    Close,
    /// Закрити вкладений рівень діалогу, що в MC — окремий діалог; фокус —
    /// на віджет, звідки людина в рівень прийшла (R-158), якщо його названо.
    Back(Option<WidgetId>),
}

/// Стан бази в записі стека модалок: фокус і курсор груп.
#[derive(Clone, Debug, Default)]
pub(crate) struct BaseState {
    pub focus: Option<WidgetId>,
    /// Курсор групи перемикачів (`radio.pos`), поки він не там, де вибір.
    pub radio: Vec<(WidgetId, usize)>,
}

impl BaseState {
    pub(crate) fn radio_pos(&self, widget: &Widget) -> usize {
        let WidgetKind::Radio { selected, .. } = widget.kind else {
            return 0;
        };
        self.radio
            .iter()
            .find(|(id, _)| *id == widget.id)
            .map_or(selected, |(_, pos)| *pos)
    }

    pub(crate) fn set_radio_pos(&mut self, id: WidgetId, pos: usize) {
        match self.radio.iter_mut().find(|(seen, _)| *seen == id) {
            Some(entry) => entry.1 = pos,
            None => self.radio.push((id, pos)),
        }
    }
}

pub(crate) fn find(widgets: &[Widget], id: WidgetId) -> Option<&Widget> {
    widgets.iter().find(|widget| widget.id == id)
}

/// Фокус, що справді може стояти: на доступному віджеті. Віджет у фокусі
/// став недоступним чи зник — наступний доступний; фокуса ще нема —
/// `initial`, інакше перший доступний.
pub(crate) fn settle(
    widgets: &[Widget],
    focus: Option<WidgetId>,
    initial: Option<WidgetId>,
) -> Option<WidgetId> {
    let usable = |id: WidgetId| find(widgets, id).is_some_and(|widget| widget.enabled);
    match focus {
        Some(id) if usable(id) => Some(id),
        Some(id) => match widgets.iter().position(|widget| widget.id == id) {
            Some(index) => widgets
                .iter()
                .cycle()
                .skip(index + 1)
                .take(widgets.len())
                .find(|widget| widget.enabled)
                .map(|widget| widget.id),
            None => widgets
                .iter()
                .find(|widget| widget.enabled)
                .map(|widget| widget.id),
        },
        None => initial.filter(|id| usable(*id)).or_else(|| {
            widgets
                .iter()
                .find(|widget| widget.enabled)
                .map(|widget| widget.id)
        }),
    }
}

/// Наступний (`forward`) чи попередній доступний віджет по колу
/// (`group_select_next_widget`).
pub(crate) fn step(widgets: &[Widget], focus: Option<WidgetId>, forward: bool) -> Option<WidgetId> {
    let len = widgets.len();
    let start = focus.and_then(|id| widgets.iter().position(|widget| widget.id == id));
    let Some(start) = start else {
        return widgets
            .iter()
            .find(|widget| widget.enabled)
            .map(|widget| widget.id);
    };
    (1..=len)
        .map(|offset| {
            if forward {
                (start + offset) % len
            } else {
                (start + len - offset % len) % len
            }
        })
        .map(|index| &widgets[index])
        .find(|widget| widget.enabled)
        .map(|widget| widget.id)
}

/// Типова кнопка (`DEFPUSH_BUTTON`).
pub(crate) fn default_button(widgets: &[Widget]) -> Option<WidgetId> {
    widgets
        .iter()
        .find(|widget| {
            widget.enabled && matches!(widget.kind, WidgetKind::Button { default: true, .. })
        })
        .map(|widget| widget.id)
}

/// Кнопка скасування (`B_CANCEL`).
pub(crate) fn cancel_button(widgets: &[Widget]) -> Option<WidgetId> {
    widgets
        .iter()
        .find(|widget| matches!(widget.kind, WidgetKind::Button { cancel: true, .. }))
        .map(|widget| widget.id)
}

/// Гаряча літера клавіші (`group_handle_hotkey`): літера без модифікаторів
/// чи з Alt, без Ctl; коли фокус у полі вводу — лише з Alt.
pub(crate) fn hotkey_char(keystroke: &gpui::Keystroke, in_field: bool) -> Option<char> {
    let modifiers = &keystroke.modifiers;
    if modifiers.control || modifiers.platform || modifiers.function {
        return None;
    }
    if in_field && !modifiers.alt {
        return None;
    }
    let mut chars = keystroke.key.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        return None;
    };
    (!ch.is_whitespace()).then(|| ch.to_lowercase().next().unwrap_or(ch))
}

fn label_hotkey(label: &str) -> Option<char> {
    let (_, key, _) = mc_text::split_hotkey(label);
    key?.chars().next()?.to_lowercase().next()
}

/// Віджет гарячої літери `ch` — спершу той, що у фокусі, далі по колу
/// всі доступні; для групи — ще й пункт.
pub(crate) fn hotkey(
    widgets: &[Widget],
    focus: Option<WidgetId>,
    ch: char,
) -> Option<(WidgetId, Option<usize>)> {
    let len = widgets.len();
    let start = focus
        .and_then(|id| widgets.iter().position(|widget| widget.id == id))
        .unwrap_or(0);
    (0..len)
        .map(|offset| &widgets[(start + offset) % len])
        .filter(|widget| widget.enabled)
        .find_map(|widget| match &widget.kind {
            WidgetKind::Radio { items, .. } => items
                .iter()
                .position(|item| label_hotkey(item) == Some(ch))
                .map(|item| (widget.id, Some(item))),
            _ => (label_hotkey(&widget.label) == Some(ch)).then_some((widget.id, None)),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn widgets() -> Vec<Widget> {
        vec![
            Widget::field(0),
            Widget::check(1, "&Files only"),
            Widget::check(2, "&Using shell patterns").enabled(false),
            Widget::radio(3, ["&Name", "&Size"], 1),
            Widget::button(4, "&OK").default(),
            Widget::button(5, "&Cancel").cancel(),
        ]
    }

    #[test]
    fn обхід_по_колу_без_недоступних() {
        let w = widgets();
        assert_eq!(step(&w, Some(1), true), Some(3));
        assert_eq!(step(&w, Some(5), true), Some(0));
        assert_eq!(step(&w, Some(0), false), Some(5));
        assert_eq!(step(&w, Some(3), false), Some(1));
        assert_eq!(step(&w, None, true), Some(0));
    }

    #[test]
    fn фокус_сходить_з_недоступного() {
        let w = widgets();
        assert_eq!(settle(&w, Some(2), None), Some(3));
        assert_eq!(settle(&w, None, Some(4)), Some(4));
        assert_eq!(settle(&w, None, Some(2)), Some(0));
        assert_eq!(settle(&w, Some(9), None), Some(0));
        assert_eq!(settle(&[], None, None), None);
    }

    #[test]
    fn гаряча_літера_спершу_поточному_далі_по_колу() {
        let mut w = widgets();
        w.push(Widget::button(6, "&Files"));
        assert_eq!(hotkey(&w, Some(0), 'f'), Some((1, None)));
        assert_eq!(hotkey(&w, Some(5), 'f'), Some((6, None)));
        assert_eq!(hotkey(&w, Some(0), 's'), Some((3, Some(1))));
        assert_eq!(
            hotkey(&w, Some(0), 'u'),
            None,
            "недоступний літерою не натискається"
        );
        assert_eq!(hotkey(&w, Some(0), 'c'), None, "Cancel — Esc, не літера (DR-517)");
    }

    #[test]
    fn літера_в_полі_лише_з_alt() {
        let key = |s: &str| gpui::Keystroke::parse(s).unwrap();
        assert_eq!(hotkey_char(&key("f"), true), None);
        assert_eq!(hotkey_char(&key("alt-f"), true), Some('f'));
        assert_eq!(hotkey_char(&key("f"), false), Some('f'));
        assert_eq!(hotkey_char(&key("shift-f"), false), Some('f'));
        assert_eq!(hotkey_char(&key("ctrl-f"), false), None);
        assert_eq!(hotkey_char(&key("space"), false), None);
    }

    /// Сирці `mc_shell` (без тестових модулів не відділяємо: шукаємо лише
    /// оголошення).
    fn sources() -> Vec<(String, String)> {
        fn walk(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    out.push((name, std::fs::read_to_string(&path).unwrap()));
                }
            }
        }
        let mut out = Vec::new();
        walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
        out
    }

    /// DB-8.1: усі 32 діалоги на базі (палітра команд, SPEC §62, — замість Quick cd) — кожен, крім Insert literal
    /// (`rawkey`, будь-яка клавіша закриває) і палітри (стрілки й набір фільтра бере сама), описує віджети; Esc, що не
    /// закриває одразу (`Escape::Back`), — лише у вкладених рівнях hotlist і
    /// Advanced chown (їхні тести — там).
    #[test]
    fn кожен_діалог_на_базі() {
        let sources = sources();
        // Свій файл — без зразків, що в ньому самому.
        let sources: Vec<_> = sources.into_iter().filter(|(name, _)| name != "dialog_base.rs").collect();
        let count = |pattern: &str| sources.iter().map(|(_, text)| text.matches(pattern).count()).sum::<usize>();
        let impls = sources.iter().map(|(_, text)| text.lines().filter(|line| line.starts_with("impl ") && line.contains("Dialog for ")).count()).sum::<usize>();
        assert_eq!(impls, 32, "діалогів має бути 32 — новий діалог додати до SPEC і цього тесту");
        // 30 описів і типовий у трейті.
        assert_eq!(count("fn widgets(&self) -> Vec<"), 31);
        let escape: Vec<&str> = sources.iter().filter(|(_, text)| text.contains("fn escape(&mut self) -> Escape")).map(|(name, _)| name.as_str()).collect();
        let mut escape = escape;
        escape.sort();
        assert_eq!(escape, ["achown.rs", "dialog.rs", "hotlist.rs"]);
    }

    /// DB-8.3: старого шляху нема — кнопок за номером малювання, своїх
    /// Tab-дій і розбору гарячих літер поза базою.
    #[test]
    fn старого_шляху_нема() {
        for (name, text) in sources() {
            if name == "dialog_base.rs" {
                continue;
            }
            for gone in ["ButtonId", "DialogSwitchColumn", "DialogSwitchBack", "focused_field", "default_action"] {
                assert!(!text.contains(gone), "{name}: {gone}");
            }
            if name != "menubar.rs" {
                assert!(!text.contains("split_hotkey"), "{name}: гарячі літери — у базі");
            }
        }
    }

    #[test]
    fn типова_й_скасування() {
        let w = widgets();
        assert_eq!(default_button(&w), Some(4));
        assert_eq!(cancel_button(&w), Some(5));
    }
}

/// Рух курсора списку клавішею (`listbox_key`, `lib/widget/listbox.c:348`):
/// новий рядок із `len`, або `None` — клавіша не руху. `page` — рядків на
/// сторінку; `wrap` — стрілки по колу (Chown, Chooser), інакше — упор.
pub(crate) fn list_motion(key: &str, current: usize, len: usize, page: usize, wrap: bool) -> Option<usize> {
    if len == 0 {
        return matches!(key, "up" | "down" | "pageup" | "pagedown" | "home" | "end").then_some(0);
    }
    let last = len - 1;
    let page = page.max(1);
    Some(match key {
        "up" if wrap && current == 0 => last,
        "up" => current.saturating_sub(1),
        "down" if wrap && current >= last => 0,
        "down" => (current + 1).min(last),
        "pageup" => current.saturating_sub(page),
        "pagedown" => (current + page).min(last),
        "home" => 0,
        "end" => last,
        _ => return None,
    })
}

#[cfg(test)]
mod list_motion_tests {
    use super::list_motion;

    #[test]
    fn рух_списку() {
        assert_eq!(list_motion("up", 0, 5, 3, false), Some(0));
        assert_eq!(list_motion("up", 0, 5, 3, true), Some(4));
        assert_eq!(list_motion("down", 4, 5, 3, true), Some(0));
        assert_eq!(list_motion("pagedown", 3, 5, 3, false), Some(4));
        assert_eq!(list_motion("end", 0, 5, 3, false), Some(4));
        assert_eq!(list_motion("x", 0, 5, 3, false), None);
    }
}

