//! Підказки клавіш на вимогу (B-002, SPEC KH-1…KH-3, DR-434). Поки людина
//! тримає Ctl і Alt без третьої клавіші, поверх екрана — оверлей: живий
//! екран притемнений, а клавіші стоять на тих речах, з якими працюють. Що не
//! має своєї речі на екрані, — блоком у правому нижньому куті.
//!
//! Що показувати і в якому блоці — шпаргалка людини, розділ `[hints]`
//! робочого keymap (KH-3.4, DR-446); вшитого переліку нема. Клавіші — з
//! keymap про місце, де зараз фокус (`keyplace`, SPEC key-place KP-2.6).

use std::time::Duration;

use gpui::{Modifiers, Task, hsla};

use super::*;
use crate::shelllayer::StripState;

/// Скільки тримати Ctl-Alt, поки з'явиться оверлей: швидша за це
/// комбінація з третьою клавішею оверлея не блимає (KH-1.1).
const HOLD: Duration = Duration::from_millis(400);

/// Стан оверлея вікна.
#[derive(Default)]
pub(crate) struct KeyHints {
    /// Відлік затримки: Ctl-Alt затиснуті, третьої клавіші ще нема.
    pending: Option<Task<()>>,
    shown: bool,
}

/// Річ панелей, на якій стоять її клавіші (KH-2.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Thing {
    /// Запис під курсором (або позначені): дії над файлом.
    Entry,
    /// Каталог активної панелі: її заголовок у рамці.
    Dir,
    /// Друга панель.
    Other,
    /// Рядок Prompt.
    Prompt,
}

impl Thing {
    /// Заголовок блоку: чиї це клавіші (KH-2.3); він же назва блоку шпаргалки.
    fn title(self) -> &'static str {
        match self {
            Thing::Entry => "File",
            Thing::Dir => "Directory",
            Thing::Other => "Other panel",
            Thing::Prompt => "Command line",
        }
    }

    /// Річ блоку шпаргалки; `Everywhere` речі не має — він у куток.
    fn of_block(block: &str) -> Option<Thing> {
        [Thing::Entry, Thing::Dir, Thing::Other, Thing::Prompt].into_iter().find(|thing| thing.title() == block)
    }
}

/// Блоки шпаргалки (KH-3.4): чотири речі панелей і куток.
pub const HINT_BLOCKS: [&str; 5] = ["File", "Directory", "Other panel", "Command line", "Everywhere"];

/// Команда шпаргалки: ім'я, як його написала людина, і дії, якими команда
/// буває: те саме ім'я в редакторі, переглядачі й терміналі — різні дії; у
/// полі вводу — ще й команда `[input]` (I-6.17).
pub struct HintCommand {
    pub name: String,
    pub actions: Vec<Box<dyn gpui::Action>>,
    pub input: Option<mc_widget::InputCommand>,
}

/// Шпаргалка робочого keymap — блоки з командами в порядку людини (KH-3.1);
/// `None` — у keymap нема `[hints]` (KH-3.2). Ставить бінарник щоразу, як
/// перев'язує клавіші.
pub struct KeyHintList(pub Option<Vec<(String, Vec<HintCommand>)>>);

impl gpui::Global for KeyHintList {}

/// Клавіша й ім'я команди.
type Hint = (String, String);

impl McShell {
    /// Ctl і Alt разом без решти модифікаторів — відлік затримки; будь-що
    /// інше — оверлей геть (KH-1.1, KH-1.2).
    pub(crate) fn key_hints_modifiers(&mut self, modifiers: &Modifiers, window: &mut Window, cx: &mut Context<Self>) {
        let chord = modifiers.control && modifiers.alt && !modifiers.shift && !modifiers.platform && !modifiers.function;
        if !chord {
            self.key_hints_hide(cx);
            return;
        }
        if self.key_hints.shown || self.key_hints.pending.is_some() {
            return;
        }
        let this = cx.entity().downgrade();
        self.key_hints.pending = Some(window.spawn(cx, async move |cx| {
            cx.background_executor().timer(HOLD).await;
            this.update(cx, |this, cx| {
                this.key_hints.pending = None;
                this.key_hints.shown = true;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Третя клавіша, миша, відпущений модифікатор, вікно без фокуса —
    /// оверлея нема, а клавіша чи клік діють як звичайно (KH-1.2).
    pub(crate) fn key_hints_hide(&mut self, cx: &mut Context<Self>) {
        self.key_hints.pending = None;
        if std::mem::take(&mut self.key_hints.shown) {
            cx.notify();
        }
    }

    /// Оверлей поверх екрана (KH-2).
    pub(crate) fn render_key_hints(&self, columns: usize, window: &Window, cx: &App) -> Option<AnyElement> {
        if !self.key_hints.shown {
            return None;
        }
        let rows = self.screen_rows(window);
        let mut placer = Placer { rows, columns, taken: Vec::new() };
        let mut blocks: Vec<(usize, usize, &str, Vec<Vec<Hint>>)> = Vec::new();
        let mut corner: Vec<Hint> = Vec::new();
        let anchors = self.anchors(window);
        let mut by_thing: Vec<(Thing, Vec<Hint>)> = Vec::new();
        let hints = self.current_hints(window, cx);
        let listed = hints.is_some();
        for (block, list) in hints.unwrap_or_else(|| vec![(String::new(), vec![(String::new(), "No [hints] in the keymap".to_string())])]) {
            match Thing::of_block(&block).filter(|thing| anchors.iter().any(|anchor| anchor.thing == *thing)) {
                Some(thing) => match by_thing.iter_mut().find(|(t, _)| *t == thing) {
                    Some((_, known)) => known.extend(list),
                    None => by_thing.push((thing, list)),
                },
                None => corner.extend(list),
            }
        }
        for anchor in &anchors {
            let Some((_, list)) = by_thing.iter().find(|(thing, _)| *thing == anchor.thing) else { continue };
            let lines = wrap(list, anchor.width);
            // Рядок заголовка — над підписами. Місця нема — команди речі йдуть
            // у куток, а не зникають (KH-2.2, KP-6.2).
            match placer.place(anchor, lines.len() + 1) {
                Some(row) => blocks.push((row, anchor.left, anchor.thing.title(), lines)),
                None => corner.extend(list.iter().cloned()),
            }
        }
        // На панелях у куток іде блок Everywhere і блоки речей, яких нема; на
        // інших екранах куток — уся шпаргалка, що тут діє.
        let title = if anchors.is_empty() || !listed { "Keys" } else { "Everywhere" };
        if let Some((row, left, lines)) = self.corner_block(&corner, columns, rows, anchors.is_empty(), &mut placer) {
            blocks.push((row, left, title, lines));
        }
        let mut overlay = div().absolute().inset_0().bg(hsla(0., 0., 0., 0.45));
        for (row, left, title, lines) in blocks {
            overlay = overlay.child(self.hint_lines(row, left, title, lines));
        }
        Some(overlay.into_any_element())
    }

    /// Шпаргалка там, де зараз фокус: блок і його команди, що тут діють і
    /// мають клавішу, — клавіша й ім'я в порядку людини (KH-3.1). `None` —
    /// шпаргалки в keymap нема (KH-3.2).
    fn current_hints(&self, window: &Window, cx: &App) -> Option<Vec<(String, Vec<Hint>)>> {
        let blocks = cx.try_global::<KeyHintList>()?.0.as_ref()?;
        let focus = window.focused(cx);
        let place = self.key_place();
        // Поле вводу у фокусі: Prompt у місці чи поле діалогу (KP-2.6).
        let layer = self.input_layer();
        let field = match layer.top() {
            crate::input::InputLayer::Modal => self.modals.top_field_focused(),
            crate::input::InputLayer::Menu => false,
            _ => layer.prompt() || layer.question(),
        };
        let key_of = |command: &HintCommand| {
            let bound = focus.as_ref().and_then(|focus| {
                command
                    .actions
                    .iter()
                    .filter(|action| window.is_action_available_in(action.as_ref(), focus))
                    .find_map(|action| crate::keyplace::key(action.as_ref(), &place))
            });
            let key = bound.or_else(|| command.input.filter(|_| field).and_then(crate::keyplace::input_key))?;
            Some((key, command.name.clone()))
        };
        Some(blocks.iter().map(|(block, commands)| (block.clone(), commands.iter().filter_map(key_of).collect())).collect())
    }

    /// Речі панелей на екрані: де вони стоять і скільки місця під підписи
    /// (KH-2.1). Поза панелями речей нема — усе йде в куток.
    fn anchors(&self, window: &Window) -> Vec<Anchor> {
        let mut anchors = Vec::new();
        if self.session.shell.shown().is_some() || !matches!(self.screen(), Screen::Panels) || self.input_layer().blocked() {
            return anchors;
        }
        let active = self.active;
        let (x, y, cols, rows) = self.panel_rect(active, window);
        let inner = cols.saturating_sub(2);
        let limit = y + rows;
        if self.mode(active) == PanelMode::Listing {
            let list = self.list(active);
            let lines = self.panel_lines(active, window).max(1);
            let shift = list.cursor.saturating_sub(list.top);
            let columns = self.layout(active, cols).columns().max(1);
            let base = cols.saturating_sub(1) / columns;
            let row = y + 2 + shift % lines;
            let left = x + 1 + base * (shift / lines);
            anchors.push(Anchor { thing: Thing::Entry, row, left, width: inner.saturating_sub(left - x - 1).max(20.min(inner)), top: y + 1, bottom: limit });
        }
        anchors.push(Anchor { thing: Thing::Dir, row: y, left: x + 1, width: inner, top: y + 1, bottom: limit });
        if !self.is_full(active) {
            let (ox, oy, ocols, orows) = self.panel_rect(active.other(), window);
            anchors.push(Anchor {
                thing: Thing::Other,
                row: oy + orows / 2,
                left: ox + 1,
                width: ocols.saturating_sub(2),
                top: oy + 1,
                bottom: oy + orows,
            });
        }
        let prompt = self.conf.config().layout.command_prompt && !matches!(self.session.shell.strip_state(), StripState::Command(_));
        let screen_rows = self.screen_rows(window);
        if prompt && screen_rows > 1 {
            let row = screen_rows - 1;
            anchors.push(Anchor { thing: Thing::Prompt, row, left: 0, width: self.window_columns(window), top: 0, bottom: row });
        }
        anchors
    }

    /// Куток: решта команд колонками в правому нижньому куті, над Prompt
    /// (KH-2.2). На екрані без речей (`wide`) блок бере всю ширину, на
    /// панелях — до двох третин. Не влізло — останній рядок каже, скільки ще.
    /// Куток стає лише на вільні рядки: не стає на свою висоту — нижчий, з
    /// «N more» (KP-6.2).
    fn corner_block(&self, hints: &[Hint], columns: usize, rows: usize, wide: bool, placer: &mut Placer) -> Option<(usize, usize, Vec<Vec<Hint>>)> {
        if hints.is_empty() || rows < 3 {
            return None;
        }
        let room = if wide { columns } else { columns * 2 / 3 };
        (1..=rows.saturating_sub(2).max(1)).rev().find_map(|height_limit| corner_lines(hints, columns, rows, room, height_limit, placer))
    }

    /// Рядки підписів: клавіша кольором гарячої літери меню, ім'я — кольором
    /// пункту (KH-2.3).
    fn hint_lines(&self, row: usize, left: usize, title: &str, lines: Vec<Vec<Hint>>) -> AnyElement {
        let title = format!(" {title} ");
        let width = lines.iter().map(|line| line_width(line)).max().unwrap_or(0).max(mc_text::display_width(&title));
        let (key_style, name_style) = (self.theme.menu_hot, self.theme.menubar);
        let title_width = mc_text::display_width(&title);
        let mut block = div()
            .absolute()
            .left(self.metrics.width_of(left))
            .top(self.metrics.line_height * row as f32)
            .flex()
            .flex_col()
            .child(self.text(format!("{title}{}", " ".repeat(width - title_width)), self.theme.menubar_selected, None));
        for line in lines {
            let mut el = div().flex().flex_row().bg(name_style.bg);
            let mut used = 0;
            for (key, name) in line {
                if !key.is_empty() {
                    let text = format!(" {key}");
                    used += mc_text::display_width(&text);
                    el = el.child(self.text(text, key_style, None));
                }
                let text = format!(" {name} ");
                used += mc_text::display_width(&text);
                el = el.child(self.text(text, name_style, None));
            }
            if used < width {
                el = el.child(self.text(" ".repeat(width - used), name_style, None));
            }
            block = block.child(el);
        }
        block.into_any_element()
    }
}

/// Місце речі: рядок, на якому вона стоїть, ліва колонка й ширина під
/// підписи, і межі, в яких їх можна класти.
struct Anchor {
    thing: Thing,
    row: usize,
    left: usize,
    width: usize,
    top: usize,
    bottom: usize,
}

/// Розкладка блоків без накладання й з рядком проміжку між ними: блок лягає
/// під річ, не вліз — над нею, далі — найближче вільне місце в межах речі.
struct Placer {
    rows: usize,
    columns: usize,
    taken: Vec<(usize, usize, usize, usize)>,
}

impl Placer {
    fn place(&mut self, anchor: &Anchor, height: usize) -> Option<usize> {
        if height == 0 {
            return None;
        }
        let right = (anchor.left + anchor.width).min(self.columns);
        let bottom = anchor.bottom.min(self.rows);
        let fits = |top: usize, taken: &[(usize, usize, usize, usize)]| {
            top >= anchor.top
                && top + height <= bottom
                // Між блоками — рядок проміжку, щоб вони не злипались.
                && taken.iter().all(|&(t, b, l, r)| top + height < t || top > b || right <= l || anchor.left >= r)
        };
        let below = anchor.row + 1;
        let above = anchor.row.checked_sub(height);
        let mut candidates = vec![below];
        candidates.extend(above);
        for distance in 1..self.rows {
            candidates.push(below + distance);
            if let Some(above) = above.and_then(|a| a.checked_sub(distance)) {
                candidates.push(above);
            }
        }
        let row = candidates.into_iter().find(|&top| fits(top, &self.taken))?;
        self.taken.push((row, row + height, anchor.left, right));
        Some(row)
    }
}

/// Куток висотою до `height_limit` рядків підписів, якщо він стає на вільне
/// місце (KP-6.2).
fn corner_lines(hints: &[Hint], columns: usize, rows: usize, room: usize, height_limit: usize, placer: &mut Placer) -> Option<(usize, usize, Vec<Vec<Hint>>)> {
    // Колонки зверху вниз, кожна завширшки свого найдовшого підпису:
    // найменше рядків, за якого колонки вміщаються в `room`.
    let fits = |down: usize| columns_widths(hints, down).iter().sum::<usize>() <= room;
    let (down, shown) = match (1..=height_limit).find(|&down| fits(down)) {
        Some(down) => (down, hints.len()),
        None => {
            // Не влізло й на всю висоту: стільки колонок, скільки
            // вміщається, а останній рядок — скільки ще лишилось.
            let down = height_limit;
            let widths = columns_widths(hints, down);
            let mut used = 0;
            let across = widths.iter().take_while(|w| {
                used += **w;
                used <= room
            }).count().max(1);
            (down, (down * across).saturating_sub(1))
        }
    };
    let widths = columns_widths(&hints[..shown], down);
    let mut lines: Vec<Vec<Hint>> = vec![Vec::new(); down];
    for (index, (key, name)) in hints.iter().take(shown).enumerate() {
        let pad = widths[index / down] - hint_width(key, name);
        lines[index % down].push((key.clone(), format!("{name}{}", " ".repeat(pad))));
    }
    if shown < hints.len() {
        lines[down - 1].push((String::new(), format!("{} more", hints.len() - shown)));
    }
    let width = lines.iter().map(|line| line_width(line)).max().unwrap_or(0);
    let left = columns.saturating_sub(width);
    let bottom = rows.saturating_sub(1);
    let anchor = Anchor { thing: Thing::Prompt, row: bottom, left, width, top: 0, bottom };
    let row = placer.place(&anchor, down + 1)?;
    Some((row, left, lines))
}

fn hint_width(key: &str, name: &str) -> usize {
    let key = if key.is_empty() { 0 } else { 1 + mc_text::display_width(key) };
    key + 2 + mc_text::display_width(name)
}

/// Ширини колонок, коли підписи лягають колонками по `down` рядків.
fn columns_widths(hints: &[Hint], down: usize) -> Vec<usize> {
    hints.chunks(down.max(1)).map(|column| column.iter().map(|(key, name)| hint_width(key, name)).max().unwrap_or(0)).collect()
}

fn line_width(line: &[Hint]) -> usize {
    line.iter().map(|(key, name)| hint_width(key, name)).sum()
}

/// Підписи речі рядками не ширше `width`.
fn wrap(hints: &[Hint], width: usize) -> Vec<Vec<Hint>> {
    let mut lines: Vec<Vec<Hint>> = Vec::new();
    let mut current: Vec<Hint> = Vec::new();
    for hint in hints {
        let size = hint_width(&hint.0, &hint.1);
        if !current.is_empty() && line_width(&current) + size > width {
            lines.push(std::mem::take(&mut current));
        }
        current.push(hint.clone());
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn колонки_своєї_ширини() {
        let hints: Vec<Hint> = ["A", "Longer", "B"].iter().map(|n| ("F1".to_string(), n.to_string())).collect();
        // « F1 A » — 6, « F1 Longer » — 11.
        assert_eq!(columns_widths(&hints, 2), vec![11, 6]);
    }

    #[test]
    fn перенос_за_шириною() {
        let hints: Vec<Hint> = ["View", "Edit", "Copy"].iter().map(|n| ("F3".to_string(), n.to_string())).collect();
        // « F3 View » — 9 знакомісць.
        assert_eq!(wrap(&hints, 18).iter().map(Vec::len).collect::<Vec<_>>(), vec![2, 1]);
    }

    #[test]
    fn блоки_не_накладаються() {
        let mut placer = Placer { rows: 20, columns: 40, taken: Vec::new() };
        let anchor = Anchor { thing: Thing::Dir, row: 0, left: 1, width: 30, top: 1, bottom: 20 };
        assert_eq!(placer.place(&anchor, 2), Some(1));
        let entry = Anchor { thing: Thing::Entry, row: 2, left: 1, width: 30, top: 1, bottom: 20 };
        // Блок Dir — рядки 1..3; під ним рядок проміжку, тож запис — з 4.
        assert_eq!(placer.place(&entry, 2), Some(4));
        let again = Anchor { thing: Thing::Other, row: 2, left: 1, width: 30, top: 1, bottom: 20 };
        assert_eq!(placer.place(&again, 1), Some(7));
    }
}
