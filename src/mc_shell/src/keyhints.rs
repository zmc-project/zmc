//! Підказки клавіш на вимогу (B-002, SPEC KH-1…KH-3, DR-434, DR-552). Поки
//! людина тримає Ctl і Alt без третьої клавіші, посеред притемненого екрана —
//! шпаргалка: таблиця F1–F12 з поверхами Sht, Alt і Ctl, розкладена, як ряд
//! клавіш на клавіатурі, а під нею групи решти команд колонками.
//!
//! Склад, групи й тексти — у `keyhints.conf` (KH-3.4): свій у
//! `~/.config/zmc/`, інакше пакета в `/etc/zmc/`. Клавіш у ньому нема: їх дає keymap про
//! місце, де зараз фокус (`keyplace`, SPEC key-place KP-2.6).

use std::time::Duration;

use gpui::{Action, Keystroke, Modifiers, Task, hsla};

use super::*;
use crate::input::InputLayer;
use crate::keyplace;

/// Скільки тримати Ctl-Alt, поки з'явиться оверлей: швидша за це
/// комбінація з третьою клавішею оверлея не блимає (KH-1.1).
const HOLD: Duration = Duration::from_millis(400);

/// Файл шпаргалки: свій — у каталозі конфігу, пакета — `package_file`.
pub(crate) const FILE_NAME: &str = "keyhints.conf";

/// Шпаргалка пакета: `/etc/zmc/keyhints.conf`.
pub(crate) fn package_file() -> std::path::PathBuf {
    mc_paths::install::conf(FILE_NAME, concat!(env!("CARGO_MANIFEST_DIR"), "/../zmc/assets/keyhints.conf"))
}

/// Назва групи з підписами таблиці F-клавіш.
const F_KEYS: &str = "F keys";

/// Стан оверлея вікна і шпаргалка.
#[derive(Default)]
pub(crate) struct KeyHints {
    /// Відлік затримки: Ctl-Alt затиснуті, третьої клавіші ще нема.
    pending: Option<Task<()>>,
    shown: bool,
    sheet: Sheet,
}

/// Місце шпаргалки: ім'я у файлі й розділ keymap, чиї там імена команд.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct HintPlace(&'static str, &'static str);

const PANELS: HintPlace = HintPlace("Panels", "filemanager");
const EDITOR: HintPlace = HintPlace("Editor", "editor");
const VIEWER: HintPlace = HintPlace("Viewer", "viewer");
const DIFF: HintPlace = HintPlace("Diff", "diffviewer");
const RUNS: HintPlace = HintPlace("Runs", "runs");
const SHELL: HintPlace = HintPlace("Shell", "shellterm");
const DIALOG: HintPlace = HintPlace("Dialog", "dialog");
const PLACES: [HintPlace; 7] = [PANELS, EDITOR, VIEWER, DIFF, RUNS, SHELL, DIALOG];

/// Група шпаргалки: команда і текст у порядку людини.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Group {
    place: HintPlace,
    title: String,
    rows: Vec<(String, String)>,
}

/// Розібраний `keyhints.conf`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Sheet(Vec<Group>);

impl Sheet {
    /// Невідоме — попередження й пропуск, решта діє (як keymap, I-6.8a).
    fn parse(text: &str) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let mut groups: Vec<Group> = Vec::new();
        // Група поточного розділу; `None` — розділ невідомий, рядки не беруться.
        let mut current: Option<usize> = None;
        let mut section = false;
        for (number, raw) in text.lines().enumerate() {
            let (number, line) = (number + 1, raw.trim());
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = true;
                let known = name.split_once('/').and_then(|(place, title)| {
                    let place = PLACES.into_iter().find(|known| known.0.eq_ignore_ascii_case(place.trim()))?;
                    Some((place, title.trim().to_string())).filter(|(_, title)| !title.is_empty())
                });
                current = known.map(|(place, title)| {
                    groups.iter().position(|group| group.place == place && group.title == title).unwrap_or_else(|| {
                        groups.push(Group { place, title, rows: Vec::new() });
                        groups.len() - 1
                    })
                });
                if current.is_none() {
                    let places = PLACES.map(|place| place.0).join(", ");
                    warnings.push(format!("{FILE_NAME}: line {number}: [{name}] is not [Place / Group]; places: {places}"));
                }
                continue;
            }
            match line.split_once('=').map(|(command, text)| (command.trim(), text.trim())) {
                Some((command, text)) if !command.is_empty() && !text.is_empty() && section => {
                    if let Some(group) = current.and_then(|at| groups.get_mut(at)) {
                        group.rows.push((command.to_string(), text.to_string()));
                    }
                }
                _ => warnings.push(format!("{FILE_NAME}: line {number}: cannot parse \"{line}\"")),
            }
        }
        (Self(groups), warnings)
    }

    /// Команди, яких нема, — за тим самим правилом імені, що й у keymap.
    fn unknown(&self, action: impl Fn(&str, &str) -> Option<Box<dyn Action>>) -> Vec<String> {
        let mut warnings = Vec::new();
        for group in &self.0 {
            for (command, _) in &group.rows {
                if command_action(group.place, command, &action).is_none() && mc_widget::InputCommand::from_name(command).is_none() {
                    warnings.push(format!("{FILE_NAME}: [{} / {}] unknown command \"{command}\"", group.place.0, group.title));
                }
            }
        }
        warnings
    }
}

/// Попередження шпаргалки `text` за таблицею дій бінарника — для його тесту.
pub fn key_hints_warnings(text: &str, action: keyplace::CommandAction) -> Vec<String> {
    let (sheet, mut warnings) = Sheet::parse(text);
    warnings.extend(sheet.unknown(action));
    warnings
}

/// Дія команди в місці; користувацька — і та, скрипта якої ще нема (CI-6.8).
fn command_action(place: HintPlace, command: &str, action: impl Fn(&str, &str) -> Option<Box<dyn Action>>) -> Option<Box<dyn Action>> {
    if command == "None" {
        return None;
    }
    action(place.1, command).or_else(|| mc_cmd::usercmd::valid_name(command).then(|| Box::new(RunUserCommand { name: command.to_string() }) as Box<dyn Action>))
}

impl KeyHints {
    /// Шпаргалка людини, а нема її файла — пакета (порядок MC,
    /// `mc_fhl_init_from_standard_files`); друге — попередження.
    pub(crate) fn load() -> (Self, Vec<String>) {
        let own = McShell::config_dir().join(FILE_NAME).fs_path().to_path_buf();
        let mut warnings = Vec::new();
        for file in [own.clone(), package_file()] {
            match std::fs::read_to_string(&file) {
                Ok(text) => {
                    let (sheet, unread) = Sheet::parse(&text);
                    warnings.extend(unread);
                    warnings.extend(sheet.unknown(keyplace::action));
                    return (Self { sheet, ..Default::default() }, warnings);
                }
                // Свого файла нема — звичайна річ.
                Err(err) if file == own && err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => warnings.push(format!("{}: {err}", file.display())),
            }
        }
        (Self::default(), warnings)
    }
}

/// Чим писати шматок рядка (KH-2.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ink {
    /// Клавіша.
    Key,
    Text,
    /// Клітинка F-клавіші без модифікатора — як кнопка смужки MC.
    Cap,
    /// Назва групи.
    Title,
    /// Лінія біля назви групи й під таблицею.
    Rule,
}

type Line = Vec<(String, Ink)>;

/// Поверх таблиці: назва модифікатора і підписи F1–F12.
type Floor = (&'static str, [Option<String>; 12]);

/// Група, як її видно тут: назва, далі клавіша й текст.
type Block = (String, Vec<(String, String)>);

/// Модифікатори поверхів у порядку таблиці і їхній запис GPUI.
const FLOORS: [(&str, &str); 4] = [("", ""), ("Sht", "shift-"), ("Alt", "alt-"), ("Ctl", "ctrl-")];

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

    /// `keyhints.conf` змінився: шпаргалка — наново, як keymap (KH-3.4).
    pub(crate) fn key_hints_reload(&mut self, cx: &mut Context<Self>) {
        let (hints, mut warnings) = KeyHints::load();
        self.key_hints.sheet = hints.sheet;
        if warnings.is_empty() {
            warnings.push(format!("{FILE_NAME}: applied"));
        }
        for warning in warnings {
            self.notice(warning, cx);
        }
        cx.notify();
    }

    /// Оверлей поверх екрана (KH-2).
    pub(crate) fn render_key_hints(&self, columns: usize, window: &Window, cx: &App) -> Option<AnyElement> {
        if !self.key_hints.shown {
            return None;
        }
        let place = self.hint_place()?;
        let rows = self.screen_rows(window);
        let (table, blocks) = self.hints_here(place, window, cx);
        let lines = sheet_lines(&table, &blocks, columns.saturating_sub(4), rows.saturating_sub(2));
        let width = lines.iter().map(|line| line_width(line)).max().unwrap_or(0);
        let theme = &self.theme;
        let style = |ink: Ink| match ink {
            Ink::Key => theme.dialog_hotkey,
            Ink::Text => theme.dialog,
            Ink::Cap => theme.dialog_focus,
            Ink::Title => theme.dialog_title,
            Ink::Rule => mc_theme::Style::new(theme.dialog.fg.opacity(0.35), theme.dialog.bg),
        };
        let blank = || self.text(" ".repeat(width + 2), theme.dialog, None);
        let mut sheet = div()
            .absolute()
            .left(self.metrics.width_of(columns.saturating_sub(width + 2) / 2))
            .top(self.metrics.line_height * (rows.saturating_sub(lines.len() + 2) / 2) as f32)
            .flex()
            .flex_col()
            .child(blank());
        for line in &lines {
            let mut el = div().flex().flex_row().bg(theme.dialog.bg).child(self.text(" ".into(), theme.dialog, None));
            for (text, ink) in line {
                el = el.child(self.text(text.clone(), style(*ink), None));
            }
            sheet = sheet.child(el.child(self.text(" ".repeat(width + 1 - line_width(line)), theme.dialog, None)));
        }
        Some(div().absolute().inset_0().bg(hsla(0., 0., 0., 0.45)).child(sheet.child(blank())).into_any_element())
    }

    /// Місце шпаргалки під фокусом; над меню F9 оверлея нема.
    fn hint_place(&self) -> Option<HintPlace> {
        let layer = self.input_layer();
        match layer.top() {
            InputLayer::Modal => return Some(DIALOG),
            InputLayer::Menu => return None,
            _ => {}
        }
        Some(match layer.screen()? {
            InputLayer::Editor => EDITOR,
            InputLayer::Viewer => VIEWER,
            InputLayer::DiffViewer => DIFF,
            InputLayer::Runs => RUNS,
            InputLayer::Run(_) | InputLayer::Shell(_) => SHELL,
            _ => PANELS,
        })
    }

    /// Що показати тут (KH-3.1): таблиця F-клавіш і групи з клавішами.
    fn hints_here(&self, place: HintPlace, window: &Window, cx: &App) -> (Vec<Floor>, Vec<Block>) {
        let focus = window.focused(cx);
        let acts = |action: &dyn Action| focus.as_ref().is_some_and(|focus| window.is_action_available_in(action, focus));
        let keys = self.key_place();
        // Поле вводу у фокусі: Prompt у місці чи поле діалогу (KP-2.6).
        let layer = self.input_layer();
        let field = match layer.top() {
            InputLayer::Modal => self.modals.top_field_focused(),
            _ => layer.prompt() || layer.question(),
        };
        let groups: Vec<&Group> = self.key_hints.sheet.0.iter().filter(|group| group.place == place).collect();
        // Тексти таблиці — з групи F-клавіш, а чого там нема — з решти.
        let (named, lists): (Vec<&Group>, Vec<&Group>) = groups.into_iter().partition(|group| group.title == F_KEYS);
        let texts: Vec<(Box<dyn Action>, &str)> = named
            .iter()
            .chain(&lists)
            .flat_map(|group| &group.rows)
            .filter_map(|(command, text)| Some((command_action(place, command, keyplace::action)?, text.as_str())))
            .collect();
        let cell = |prefix: &str, number: usize| {
            let action = keyplace::command(&Keystroke::parse(&format!("{prefix}f{number}")).ok()?, &keys)?;
            if action.partial_eq(&gpui::NoAction) || !acts(action.as_ref()) {
                return None;
            }
            let text = texts.iter().find(|(known, _)| known.partial_eq(action.as_ref())).map(|(_, text)| text.to_string());
            Some(text.unwrap_or_else(|| match action.as_any().downcast_ref::<RunUserCommand>() {
                Some(command) => command.name.clone(),
                None => action.name().rsplit("::").next().unwrap_or_default().to_string(),
            }))
        };
        let table = FLOORS.map(|(name, prefix)| (name, std::array::from_fn(|at| cell(prefix, at + 1))));
        let table = table.into_iter().filter(|(_, cells): &Floor| cells.iter().any(Option::is_some)).collect();
        let key_of = |command: &str| {
            let bound = command_action(place, command, keyplace::action).filter(|action| acts(action.as_ref())).map(|action| keyplace::keys(action.as_ref(), &keys, |action| self.prompt_passes(action)));
            let input = || mc_widget::InputCommand::from_name(command).filter(|_| field).and_then(keyplace::input_key);
            // Клавіша F уже є в таблиці: у списку — інша, а нема її — нічого.
            match bound.filter(|keys| !keys.is_empty()) {
                Some(keys) => keys.into_iter().find(|key| !is_f_key(key)),
                None => input(),
            }
        };
        let blocks = lists
            .iter()
            .map(|group| (group.title.clone(), group.rows.iter().filter_map(|(command, text)| Some((key_of(command)?, text.clone()))).collect()))
            .filter(|(_, rows): &Block| !rows.is_empty())
            .collect();
        (table, blocks)
    }
}

/// `Alt-F7`, `F3` — клавіша таблиці; акорд — ні.
fn is_f_key(key: &str) -> bool {
    !key.contains(' ') && key.rsplit('-').next().and_then(|key| key.strip_prefix('F')).is_some_and(|number| !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()))
}

/// Шпаргалка не ширша за `width` і не вища за `height` (KH-2.2).
fn sheet_lines(table: &[Floor], blocks: &[Block], width: usize, height: usize) -> Vec<Line> {
    let mut lines = table_lines(table, width);
    let table_width = lines.iter().map(|line| line_width(line)).max().unwrap_or(0);
    let lists = block_lines(blocks, table_width, width);
    if !lines.is_empty() && !lists.is_empty() {
        lines.push(vec![("─".repeat(table_width.max(lists.iter().map(|line| line_width(line)).max().unwrap_or(0))), Ink::Rule)]);
    }
    lines.extend(lists);
    if lines.is_empty() {
        return vec![vec![(format!("No key hints for this place in {FILE_NAME}"), Ink::Text)]];
    }
    // Не влізло — видно, скільки ще: шпаргалка не вдає, що це все.
    if lines.len() > height.max(1) {
        let cut = lines.split_off(height.max(1) - 1);
        let more = cut.iter().flatten().filter(|(_, ink)| *ink == Ink::Key).count();
        lines.push(vec![(format!("{more} more"), Ink::Text)]);
    }
    lines
}

/// Ширина назви поверху разом із проміжком.
const FLOOR: usize = 4;

/// Таблиця F-клавіш: ряд на дванадцять клавіш із проміжками після F4 і F8, як
/// на клавіатурі; вужче вікно — два ряди по шість, один під одним.
fn table_lines(table: &[Floor], width: usize) -> Vec<Line> {
    if table.is_empty() {
        return Vec::new();
    }
    let need = table.iter().flat_map(|(_, cells)| cells.iter().flatten()).map(|text| mc_text::display_width(text)).max().unwrap_or(0).max(3) + 1;
    let halves = FLOOR + 12 * need + 1 > width;
    let cell = if halves { need.min((width + 1).saturating_sub(FLOOR) / 6).max(4) } else { need };
    let parts = if halves { vec![0..6, 6..12] } else { std::iter::once(0..12).collect() };
    let mut lines = Vec::new();
    for part in parts {
        let spaces = |at: usize| if at + 1 == part.end { 0 } else if !halves && (at + 1).is_multiple_of(4) { 2 } else { 1 };
        if !lines.is_empty() {
            lines.push(Line::new());
        }
        let mut head: Line = vec![(" ".repeat(FLOOR), Ink::Text)];
        for at in part.clone() {
            head.push((mc_text::pad_right(&format!("F{}", at + 1), cell - 1 + spaces(at)), Ink::Key));
        }
        lines.push(head);
        for (name, cells) in table {
            if cells[part.clone()].iter().all(Option::is_none) {
                continue;
            }
            let mut line: Line = vec![(mc_text::pad_right(name, FLOOR), Ink::Key)];
            for at in part.clone() {
                let text = mc_text::truncate_right(cells[at].as_deref().unwrap_or_default(), cell - 1);
                line.push((mc_text::pad_right(&text, cell - 1), if name.is_empty() { Ink::Cap } else { Ink::Text }));
                line.push((" ".repeat(spaces(at)), Ink::Text));
            }
            lines.push(line);
        }
    }
    lines
}

/// Найменший і найбільший проміжок між колонками груп.
const GAP: std::ops::RangeInclusive<usize> = 3..=12;

/// Групи колонками: колонок стільки, скільки влазить у `limit`, групи йдуть
/// підряд згори вниз; зайве місце до ширини таблиці — у проміжки.
fn block_lines(blocks: &[Block], table_width: usize, limit: usize) -> Vec<Line> {
    let columns = (1..=blocks.len()).rev().map(|count| pack(blocks, count)).find(|columns| {
        columns.len() == 1 || columns.iter().map(|column| column_width(column)).sum::<usize>() + GAP.start() * (columns.len() - 1) <= limit
    });
    let Some(columns) = columns else { return Vec::new() };
    let used: usize = columns.iter().map(|column| column_width(column)).sum();
    let gap = (table_width.saturating_sub(used) / (columns.len() - 1).max(1)).clamp(*GAP.start(), *GAP.end());
    let drawn: Vec<Vec<Line>> = columns.iter().map(|column| column_lines(column)).collect();
    let height = drawn.iter().map(Vec::len).max().unwrap_or(0);
    (0..height)
        .map(|row| {
            let mut line = Line::new();
            for (at, column) in drawn.iter().enumerate() {
                let own = column.get(row).cloned().unwrap_or_default();
                let after = if at + 1 < drawn.len() { gap } else { 0 };
                let pad = column_width(columns[at]) - line_width(&own) + after;
                line.extend(own);
                line.push((" ".repeat(pad), Ink::Text));
            }
            line
        })
        .collect()
}

/// Групи підряд у щонайбільше `count` колонок найменшої висоти.
fn pack(blocks: &[Block], count: usize) -> Vec<&[Block]> {
    let height = |blocks: &[Block]| blocks.iter().map(|(_, rows)| rows.len() + 2).sum::<usize>();
    (1..=height(blocks))
        .find_map(|limit| {
            let mut columns = Vec::new();
            let mut rest = blocks;
            while !rest.is_empty() {
                let fit = (1..=rest.len()).take_while(|&n| height(&rest[..n]) <= limit).last()?;
                let (column, after) = rest.split_at(fit);
                columns.push(column);
                rest = after;
            }
            (columns.len() <= count).then_some(columns)
        })
        .unwrap_or_else(|| vec![blocks])
}

/// Ширина клавіш колонки разом із проміжком до тексту.
fn key_width(column: &[Block]) -> usize {
    column.iter().flat_map(|(_, rows)| rows).map(|(key, _)| mc_text::display_width(key)).max().unwrap_or(0) + 2
}

fn column_width(column: &[Block]) -> usize {
    let text = column.iter().flat_map(|(_, rows)| rows).map(|(_, text)| mc_text::display_width(text)).max().unwrap_or(0);
    let title = column.iter().map(|(title, _)| mc_text::display_width(title)).max().unwrap_or(0);
    (key_width(column) + text).max(title)
}

fn column_lines(column: &[Block]) -> Vec<Line> {
    let (keys, width) = (key_width(column), column_width(column));
    let mut lines = Vec::new();
    for (title, rows) in column {
        if !lines.is_empty() {
            lines.push(Line::new());
        }
        let rule = width.saturating_sub(mc_text::display_width(title) + 1);
        lines.push(vec![(title.clone(), Ink::Title), (" ".repeat(rule.min(1)), Ink::Text), ("─".repeat(rule), Ink::Rule)]);
        lines.extend(rows.iter().map(|(key, text)| vec![(mc_text::pad_right(key, keys), Ink::Key), (text.clone(), Ink::Text)]));
    }
    lines
}

fn line_width(line: &[(String, Ink)]) -> usize {
    line.iter().map(|(text, _)| mc_text::display_width(text)).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn floor(name: &'static str, texts: &[(usize, &str)]) -> Floor {
        (name, std::array::from_fn(|at| texts.iter().find(|(number, _)| *number == at + 1).map(|(_, text)| text.to_string())))
    }

    fn block(title: &str, rows: usize) -> Block {
        (title.into(), (0..rows).map(|row| (format!("Alt-{row}"), "text".into())).collect())
    }

    fn plain(line: &Line) -> String {
        line.iter().map(|(text, _)| text.as_str()).collect::<String>().trim_end().to_string()
    }

    #[test]
    fn файл_шпаргалки() {
        let (sheet, warnings) = Sheet::parse("# x\n[panels / Go to]\nFind = Find file\n[Panels / Go to]\nHotList = Hotlist\n[Nope / A]\nCopy = c\n[Editor]\nFind\n");
        assert_eq!(sheet.0, vec![Group { place: PANELS, title: "Go to".into(), rows: vec![("Find".into(), "Find file".into()), ("HotList".into(), "Hotlist".into())] }]);
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        let (package, warnings) = Sheet::parse(include_str!("../../zmc/assets/keyhints.conf"));
        assert_eq!(warnings, Vec::<String>::new());
        for place in PLACES {
            assert!(package.0.iter().any(|group| group.place == place && group.title == F_KEYS), "{place:?}");
        }
    }

    #[test]
    fn таблиця_як_ряд_клавіш() {
        let table = [floor("", &[(1, "One"), (5, "Five"), (12, "Last")]), floor("Alt", &[(5, "Link")])];
        let wide = table_lines(&table, 200);
        assert_eq!(plain(&wide[0]), "    F1   F2   F3   F4    F5   F6   F7   F8    F9   F10  F11  F12");
        assert_eq!(plain(&wide[1]), "    One                  Five                                Last");
        assert_eq!(plain(&wide[2]), "Alt                      Link");
        // Вужче — два ряди по шість; поверх без клавіш у половині пропущено.
        let narrow = table_lines(&table, 50);
        assert_eq!(narrow.iter().map(plain).filter(|line| line.starts_with("Alt")).count(), 1);
        assert_eq!(narrow.len(), 6);
        assert!(narrow.iter().all(|line| line_width(line) <= 50));
    }

    #[test]
    fn групи_колонками() {
        let blocks = [block("A", 5), block("B", 2), block("C", 2), block("D", 1)];
        assert_eq!(pack(&blocks, 3).iter().map(|column| column.len()).collect::<Vec<_>>(), vec![1, 1, 2]);
        for limit in [12, 30, 80] {
            let lines = block_lines(&blocks, 0, limit);
            assert!(lines.iter().all(|line| line_width(line) <= limit), "{limit}");
            assert_eq!(lines.iter().flatten().filter(|(_, ink)| *ink == Ink::Key).count(), 10, "{limit}");
        }
        // Не влізло у висоту — останній рядок каже, скільки ще.
        let cut = sheet_lines(&[], &blocks, 12, 4);
        assert_eq!((cut.len(), plain(&cut[3])), (4, "8 more".to_string()));
    }

    #[test]
    fn клавіша_таблиці() {
        assert!(is_f_key("F3") && is_f_key("Alt-F12"));
        assert!(!is_f_key("Alt-F") && !is_f_key("Ctl-x F3") && !is_f_key("F"));
    }
}
