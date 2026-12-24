//! Пошук і заміна в редакторі (`editsearch.c`): діалоги «Search» і
//! «Replace», запит «Confirm replace», рушій `mc_search` чотирьох типів.

use std::ops::Range;

use regex::bytes::Regex;

pub(crate) use mc_textfile::search::{SearchOptions, build, find};

use super::*;
use crate::dialog::DialogKey;
use crate::dialog_base::{Widget, WidgetId};
use mc_textfile::usertext::UserText as _;

/// `mc_search__list_types`.
const TYPES: [&str; 4] = ["No&rmal", "Re&gular expression", "He&xadecimal", "Wil&dcard search"];
/// Прапорці `edit_search_options` у порядку діалогу; «Whole lines» — наше,
/// для «Select all» (SPEC I-19.8a), з вільною в діалозі літерою `i`: Alt-h —
/// історія поля, як у MC (SPEC key-place KP-5.2, R-128).
const CHECKS: [&str; 6] = [
    "Cas&e sensitive",
    "&Backwards",
    "In se&lection",
    "&Whole words",
    "&All charsets",
    "Whole l&ines",
];
/// `STR_E_NOTFOUND`.
pub(crate) const NOT_FOUND: &str = "Search string not found";
/// Ширина quick-діалогу (`WRect r = { -1, -1, 0, 58 }`).
pub(crate) const DIALOG_COLS: usize = 58;

/// `find` у межах `b`, лише збіги всередині одного з `pieces` (порожні —
/// будь-які).
fn find_in(
    re: &Regex,
    text: &[u8],
    options: &SearchOptions,
    mut from: usize,
    b: Range<usize>,
    pieces: &[Range<usize>],
) -> Option<Range<usize>> {
    loop {
        let hit = find(re, text, options, from, b.start, b.end)?;
        if pieces.is_empty() || pieces.iter().any(|p| p.start <= hit.start && hit.end <= p.end) {
            return Some(hit);
        }
        if options.backwards() {
            from = hit.start.checked_sub(1)?;
        } else {
            from = hit.start + 1;
        }
    }
}

/// `mc_search_prepare_replace_str`: для виразу — `\0`–`\9` і `\n`, `\t`;
/// для шаблону — `\N` за `*` / `?` по порядку; решта — як є.
pub(crate) fn replacement(re: &Regex, text: &[u8], found: &Range<usize>, repl: &str, options: &SearchOptions) -> String {
    if options.kind != 1 && options.kind != 3 {
        return repl.to_string();
    }
    // Групи — того самого збігу, що замінюється: текст до його кінця, тож
    // ні межа «In selection», ні пізніший збіг їх не підмінять (R-18).
    let Some(caps) = text.get(..found.end).and_then(|cut| re.captures_at(cut, found.start)).filter(|caps| caps.get(0).is_some_and(|m| m.range() == *found)) else {
        return repl.to_string();
    };
    let group = |n: usize| {
        caps.get(n)
            .map(|m| String::from_utf8_lossy(m.as_bytes()).into_owned())
            .unwrap_or_default()
    };
    let mut out = String::new();
    let mut chars = repl.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some(d @ '0'..='9') => out.push_str(&group(d as usize - '0' as usize)),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Віджети діалогу пошуку: поля з нуля, група типів, прапорці з `S_CHECK`
/// (за індексом у `CHECKS`), кнопки з `S_BUTTON`.
const S_TYPE: WidgetId = 2;
const S_CHECK: WidgetId = 10;
const S_BUTTON: WidgetId = 20;

/// Діалог «Search» / «Replace».
pub(crate) struct SearchDialog {
    replace: bool,
    /// Діалог переглядача (`mcview_dialog_search`): без «In selection» і
    /// «Find all».
    pub(crate) viewer: bool,
    pub(crate) inputs: Vec<Input>,
    options: SearchOptions,
    /// Натиснута кнопка.
    button: usize,
}

/// `MC_HISTORY_SHARED_SEARCH`: спільна історія пошуку редактора,
/// переглядача й Find.
pub(crate) const SHARED_SEARCH: &str = "mc.shared.search";

impl SearchDialog {
    pub(crate) fn title(&self) -> &'static str {
        if self.replace { "Replace" } else { "Search" }
    }

    fn buttons(&self) -> &'static [&'static str] {
        if self.replace || self.viewer {
            &["&OK", "&Cancel"]
        } else {
            &["&OK", "&Find all", "&Select all", "&Cancel"]
        }
    }

    /// Прапорці діалогу: індекси в `CHECKS`.
    fn checks(&self) -> &'static [usize] {
        if self.viewer { &[0, 1, 3, 4] } else { &[0, 1, 2, 3, 4, 5] }
    }

}

/// Запит «Confirm replace» (`edit_dialog_replace_prompt_show`).
pub(crate) struct ReplacePrompt {
    from: String,
    to: String,
    /// Натиснута кнопка: 3 — Cancel.
    answer: usize,
    /// Рядок і колонка діалогу на екрані.
    y: usize,
    x: usize,
}

const PROMPT_BUTTONS: [&str; 4] = ["&Replace", "A&ll", "&Skip", "&Cancel"];

/// Поточна заміна (`edit_replace_cmd`).
struct ReplaceRun {
    regex: Regex,
    to: String,
    /// 0 — питати, 1 — усе (`replace_mode`).
    all: bool,
    times: usize,
    /// Збіг на нулі назад замінено — далі шукати нічого.
    ended: bool,
}

/// Параметри пошуку вікна (SO-4.6): спільні для всіх екранів, як у MC
/// (`edit_search_options` і останні рядки, `mcview_search_options` і
/// `last_search_string`) — один тип, примірник редактора й переглядача.
#[derive(Default)]
pub(crate) struct SearchState {
    pub options: SearchOptions,
    pub last: Option<String>,
    /// `saved1`, `saved2` заміни.
    saved: Option<(String, String)>,
}

/// Один шлях «рядок пошуку → вираз» (SO-4.7): помилка — текстом для
/// людини.
pub(crate) fn compile(pattern: &str, options: &SearchOptions) -> Result<Regex, String> {
    build(pattern, options)
}

/// Стиль знайденого — `viewselected` MC (жовте на cyan): лише колір тексту
/// губився б у підсвітці синтаксису.
pub(crate) fn found_style(theme: &Theme) -> mc_theme::Style {
    mc_theme::Style::new(theme.palette.yellow, theme.palette.cyan)
}

/// Пошук у буфері екрана (SO-4.6): позиція й заміна, що йде, — свої в
/// кожного екрана.
#[derive(Default)]
pub(crate) struct ScreenSearch {
    /// `search_start`, знайдене й курсор після нього: курсор зрушив — пошук
    /// іде від курсора, як після будь-якої команди в MC.
    next: Option<(usize, Range<usize>, usize)>,
    run: Option<ReplaceRun>,
}

impl SearchDialog {
    /// «Search» переглядача з останнім рядком і його опціями.
    pub(crate) fn for_viewer(last: &str, options: SearchOptions, history: Vec<String>) -> Self {
        Self {
            replace: false,
            viewer: true,
            inputs: vec![Input::new(last, DIALOG_COLS - 6).with_history(SHARED_SEARCH, history)],
            options,
            button: 0,
        }
    }
}

impl McShell {
    fn screen_search(&self) -> Option<&ScreenSearch> {
        self.file().map(|file| &file.search)
    }

    fn screen_search_mut(&mut self) -> Option<&mut ScreenSearch> {
        self.file_mut().map(|file| &mut file.search)
    }

    fn set_search_next(&mut self, next: Option<(usize, Range<usize>, usize)>) {
        if let Some(search) = self.screen_search_mut() {
            search.next = next;
        }
    }

    fn set_replace_run(&mut self, run: Option<ReplaceRun>) {
        if let Some(search) = self.screen_search_mut() {
            search.run = run;
        }
    }

    /// Редактор, у якому шукають: у редагуванні — редактор файла, у
    /// перегляді сирців — редактор read-only.
    fn editor_mut(&mut self) -> Option<&mut mc_editor::McEditor> {
        if self.active_editor().is_some() {
            self.active_editor_mut()
        } else {
            self.active_source_mut()
        }
    }

    /// F7 / F4: діалог (`edit_dialog_search_show`, `edit_dialog_replace_show`).
    pub(crate) fn open_search_dialog(&mut self, replace: bool, cx: &mut Context<Self>) {
        let (first, second) = if replace {
            self.edit_search.saved.clone().unwrap_or_default()
        } else {
            (self.edit_search.last.clone().unwrap_or_default(), String::new())
        };
        let mut inputs = vec![self.history_input(first, DIALOG_COLS - 6, SHARED_SEARCH)];
        if replace {
            inputs.push(self.history_input(second, DIALOG_COLS - 6, "replace"));
        }
        let options = self.edit_search.options;
        self.show_dialog(SearchDialog {
            replace,
            viewer: false,
            inputs,
            options,
            button: 0,
        });
        cx.notify();
    }

    pub(crate) fn editor_search(&mut self, _: &EditorSearch, window: &mut Window, cx: &mut Context<Self>) {
        // Перший етап F4 — пошуком файла переглядача по всьому файлу (FS-4.2).
        if self.first_stage_window() {
            self.viewer_search(&crate::ViewerSearchDialog, window, cx);
            return;
        }
        if self.editor_mut().is_some() {
            self.open_search_dialog(false, cx);
        }
    }

    /// Sht-F7 (`edit_search_cmd (edit, TRUE)`).
    pub(crate) fn editor_search_continue(
        &mut self,
        _: &EditorSearchContinue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.first_stage_window() {
            self.viewer_search_continue(&crate::ViewerSearchContinue, window, cx);
            return;
        }
        if self.editor_mut().is_none() {
            return;
        }
        match self.edit_search.last.clone() {
            Some(last) => self.do_search(&last, window, cx),
            None => self.open_search_dialog(false, cx),
        }
    }

    pub(crate) fn editor_replace(&mut self, _: &EditorReplace, window: &mut Window, cx: &mut Context<Self>) {
        let _ = window;
        if self.editor_mut().is_some() {
            self.open_search_dialog(true, cx);
        }
    }

    /// Sht-F4 (`edit_replace_cmd (edit, TRUE)`).
    pub(crate) fn editor_replace_continue(
        &mut self,
        _: &EditorReplaceContinue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor_mut().is_none() {
            return;
        }
        match self.edit_search.saved.clone() {
            Some((from, to)) => self.start_replace(from, to, window, cx),
            None => self.open_search_dialog(true, cx),
        }
    }

    /// `search_start`: продовження пошуку, якщо курсор не рухався.
    fn search_start(&mut self, cx: &mut Context<Self>) -> (usize, Option<Range<usize>>) {
        let cursor = self.editor_mut().map(|e| e.cursor_offset(cx)).unwrap_or(0);
        match self.screen_search().and_then(|search| search.next.clone()) {
            Some((start, found, at)) if at == cursor => (start, Some(found)),
            _ => (cursor, None),
        }
    }

    /// Межі пошуку: блок з «In selection» або весь текст.
    fn search_bounds(&mut self, len: usize, replace: bool, cx: &mut Context<Self>) -> Option<Range<usize>> {
        // Шматки виділення («Select all») — межі заміни й без «In selection»:
        // F4 над шматками діє лише в них (I-19.8a, R-78).
        if !self.edit_search.options.in_selection() && !(replace && self.editor_mut().is_some_and(|e| e.pieces_marked())) {
            return Some(0..len);
        }
        let editor = self.editor_mut()?;
        editor.block_range(cx).map(|r| r.start.0..r.end.0)
    }

    /// Шматки виділення з «In selection» (вертикальний блок, «Select all»):
    /// збіг має лежати в одному з них. Один шматок — досить меж.
    fn search_pieces(&mut self, replace: bool, cx: &mut Context<Self>) -> Vec<Range<usize>> {
        if !self.edit_search.options.in_selection() && !(replace && self.editor_mut().is_some_and(|e| e.pieces_marked())) {
            return Vec::new();
        }
        let pieces = self.editor_mut().map(|e| e.mark_ranges(cx)).unwrap_or_default();
        if pieces.len() > 1 { pieces } else { Vec::new() }
    }

    /// `edit_do_search`.
    fn do_search(&mut self, pattern: &str, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.edit_search.options;
        let regex = match compile(pattern, &options) {
            Ok(regex) => regex,
            Err(err) => {
                self.search_error(&err, cx);
                return;
            }
        };
        let Some(text) = self.editor_mut().map(|e| e.text(cx)) else {
            return;
        };
        let bytes = text.as_bytes();
        let (mut start, found) = self.search_start(cx);
        // Порожній збіг (`^`, `$`): далі — з наступного знака, інакше той
        // самий збіг знову (codeReview260927 WGF #61).
        if let Some(found) = &found
            && found.is_empty()
            && !options.backwards()
            && start == found.end
        {
            start += text.after(text.clip(start)).chars().next().map_or(1, char::len_utf8);
        }
        // Не знайти те саме вдруге (`found_start ± 1`).
        if let Some(found) = &found {
            if options.backwards() && start == found.start + 1 {
                start -= 1;
            } else if !options.backwards() && start + 1 == found.start {
                start += 1;
            }
        }
        let bounds = self.search_bounds(bytes.len(), false, cx);
        let pieces = self.search_pieces(false, cx);
        let hit = bounds.and_then(|b| {
            let from = if options.in_selection() && found.is_none() {
                if options.backwards() { b.end } else { b.start }
            } else if options.backwards() {
                start.min(b.end)
            } else {
                start.max(b.start)
            };
            find_in(&regex, bytes, &options, from, b, &pieces)
        });
        match hit {
            Some(found) => self.show_hit(pattern, found, options.backwards(), window, cx),
            None => {
                self.set_search_next(None);
                self.clear_found(cx);
                self.search_message("Search", NOT_FOUND, cx);
            }
        }
    }

    fn show_hit(&mut self, pattern: &str, found: Range<usize>, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.trail_search(pattern, found.start as u64, window, cx);
        let found_style = found_style(&self.theme);
        let next = if backwards {
            found.start.saturating_sub(1)
        } else {
            found.end
        };
        if let Some(editor) = self.editor_mut() {
            editor.goto_offset(found.start, window, cx);
            editor.show_found(Some(found.clone()), found_style, cx);
        }
        self.set_search_next(Some((next, found.clone(), found.start)));
        cx.notify();
    }

    fn clear_found(&mut self, cx: &mut Context<Self>) {
        let style = found_style(&self.theme);
        if let Some(editor) = self.editor_mut() {
            editor.show_found(None, style, cx);
        }
    }

    /// Вираз не зібрався (SO-4.7): помилка з її текстом, однаково скрізь.
    pub(crate) fn search_error(&mut self, err: &str, cx: &mut Context<Self>) {
        self.modals.error(err);
        cx.notify();
    }

    fn search_message(&mut self, title: &str, body: &str, cx: &mut Context<Self>) {
        self.modals.message(title, body);
        cx.notify();
    }

    /// «Find all» (`search_create_bookmark`): старі закладки геть, на кожному
    /// рядку зі збігом — закладка знайденого, курсор — на перший збіг.
    fn find_all(&mut self, pattern: &str, window: &mut Window, cx: &mut Context<Self>) {
        let options = SearchOptions {
            checks: {
                let mut c = self.edit_search.options.checks;
                c[1] = false;
                c
            },
            ..self.edit_search.options
        };
        let regex = match compile(pattern, &options) {
            Ok(regex) => regex,
            Err(err) => return self.search_error(&err, cx),
        };
        let Some(text) = self.editor_mut().map(|e| e.text(cx)) else {
            return;
        };
        let mut rows = Vec::new();
        let mut first = None;
        let (mut at, mut row, mut counted) = (0, 0u32, 0);
        while let Some(hit) = find(&regex, text.as_bytes(), &options, at, 0, text.len()) {
            row += text.as_bytes()[counted..hit.start].iter().filter(|b| **b == b'\n').count() as u32;
            counted = hit.start;
            if rows.last() != Some(&row) {
                rows.push(row);
            }
            at = hit.start + 1;
            first.get_or_insert(hit);
            if at > text.len() {
                break;
            }
        }
        let Some(first) = first else {
            return self.search_message("Search", NOT_FOUND, cx);
        };
        if let Some(editor) = self.editor_mut() {
            editor.set_found_bookmarks(&rows, cx);
        }
        self.show_hit(pattern, first, false, window, cx);
    }

    /// «Select all» (SPEC I-19.8a): усі збіги — у межах виділення,
    /// якщо воно є, інакше в усьому файлі — стають виділенням із шматків;
    /// з «Whole lines» — цілі рядки зі збігами.
    fn select_all(&mut self, pattern: &str, cx: &mut Context<Self>) {
        let options = SearchOptions {
            checks: {
                let mut c = self.edit_search.options.checks;
                c[1] = false;
                c
            },
            ..self.edit_search.options
        };
        let regex = match compile(pattern, &options) {
            Ok(regex) => regex,
            Err(err) => return self.search_error(&err, cx),
        };
        let Some(editor) = self.editor_mut() else {
            return;
        };
        let text = editor.text(cx);
        let marked = editor.mark_ranges(cx);
        let bounds: Vec<Range<usize>> = if marked.is_empty() { std::iter::once(0..text.len()).collect() } else { marked };
        let scope = bounds[0].start..bounds[bounds.len() - 1].end;
        let mut found = Vec::new();
        for bound in &bounds {
            let mut at = bound.start;
            while let Some(hit) = find(&regex, text.as_bytes(), &options, at, bound.start, bound.end) {
                at = if hit.end > hit.start { hit.end } else { hit.end + 1 };
                if hit.end > hit.start {
                    found.push(hit);
                }
                if at > bound.end {
                    break;
                }
            }
        }
        if found.is_empty() {
            return self.search_message("Search", NOT_FOUND, cx);
        }
        if options.whole_lines() {
            found = mc_editor::marks::whole_lines(&text, &found);
        }
        if let Some(editor) = self.editor_mut() {
            editor.set_pieces(found, scope, cx);
        }
        self.editor_observed(cx);
    }

    /// OK діалогу: пошук чи заміна.
    fn search_dialog_done(&mut self, dialog: SearchDialog, window: &mut Window, cx: &mut Context<Self>) {
        let button = dialog.button;
        if dialog.viewer {
            let text = dialog.inputs[0].value().to_string();
            self.viewer_search_dialog_done(text, dialog.options, window, cx);
            return;
        }
        self.edit_search.options = dialog.options;
        let first = dialog.inputs[0].value().to_string();
        if first.is_empty() {
            return;
        }
        if dialog.replace {
            let to = dialog.inputs[1].value().to_string();
            self.edit_search.saved = Some((first.clone(), to.clone()));
            self.start_replace(first, to, window, cx);
            return;
        }
        self.edit_search.last = Some(first.clone());
        if button == 1 {
            self.find_all(&first, window, cx);
        } else if button == 2 {
            self.select_all(&first, cx);
        } else {
            self.do_search(&first, window, cx);
        }
    }

    fn start_replace(&mut self, from: String, to: String, window: &mut Window, cx: &mut Context<Self>) {
        let regex = match compile(&from, &self.edit_search.options) {
            Ok(regex) => regex,
            Err(err) => return self.search_error(&err, cx),
        };
        self.set_replace_run(Some(ReplaceRun {
            regex,
            to,
            all: false,
            times: 0,
            ended: false,
        }));
        self.replace_step(window, cx);
    }

    /// Крок циклу `edit_replace_cmd`: наступний збіг і запит або заміна.
    fn replace_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        loop {
            let options = self.edit_search.options;
            let Some(text) = self.editor_mut().map(|e| e.text(cx)) else {
                self.set_replace_run(None);
                return;
            };
            let (start, previous) = self.search_start(cx);
            let bounds = self.search_bounds(text.len(), true, cx);
            let pieces = self.search_pieces(true, cx);
            let Some(run) = self.screen_search().and_then(|search| search.run.as_ref()) else {
                return;
            };
            let all = run.all;
            // Збіг на нулі при пошуку назад — останній: крок назад від нуля
            // знову нуль (codeReview261006 WGF #72).
            let hit = bounds.filter(|_| !run.ended).and_then(|b| {
                // «In selection» — з краю блоку, як Search, а не від курсора
                // (codeReview261006 #45).
                let from = if options.in_selection() && previous.is_none() {
                    if options.backwards() { b.end } else { b.start }
                } else if options.backwards() {
                    start.min(b.end)
                } else {
                    start.max(b.start)
                };
                find_in(&run.regex, text.as_bytes(), &options, from, b, &pieces)
            });
            let Some(found) = hit else {
                let run = self.screen_search_mut().and_then(|search| search.run.take());
                self.clear_found(cx);
                match run {
                    Some(run) if run.times == 0 => self.search_message("Search", NOT_FOUND, cx),
                    Some(run) if run.all => self.search_message(
                        "Replace",
                        &format!("{} replacements made", run.times),
                        cx,
                    ),
                    _ => {}
                }
                return;
            };
            let (from, to) = self.edit_search.saved.clone().unwrap_or_default();
            self.show_hit(&from, found.clone(), options.backwards(), window, cx);
            if !all {
                self.show_replace_prompt(&from, &to, window, cx);
                return;
            }
            self.replace_one(found, window, cx);
        }
    }

    /// Заміна знайденого; пошук далі — за вставленим.
    fn replace_one(&mut self, found: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.edit_search.options;
        let Some(text) = self.editor_mut().map(|e| e.text(cx)) else {
            return;
        };
        let Some(run) = self.screen_search_mut().and_then(|search| search.run.as_mut()) else {
            return;
        };
        let repl = replacement(&run.regex, text.as_bytes(), &found, &run.to, &options);
        run.times += 1;
        run.ended = options.backwards() && found.start == 0;
        let len = found.end - found.start;
        let next = if options.backwards() {
            found.start.saturating_sub(1)
        } else {
            found.start + repl.len() + usize::from(len == 0)
        };
        if let Some(editor) = self.editor_mut() {
            editor.replace(found.clone(), &repl, cx);
            editor.goto_offset(found.start, window, cx);
        }
        self.set_search_next(Some((next, found.start..found.start + repl.len(), found.start)));
    }

    /// «Confirm replace»: під серединою редактора, над курсором, якщо той
    /// під діалогом.
    fn show_replace_prompt(&mut self, from: &str, to: &str, window: &mut Window, cx: &mut Context<Self>) {
        let columns = self.window_columns(window);
        let status = self.active_editor().map(|state| state.status(window, cx));
        let curs_row = status.map_or(0, |s| s.line.saturating_sub(s.top_line) as usize);
        // Редактор — з рядка 1 до верху strip (ST-2.3).
        let lines = self.file_rows(window);
        let x = 1;
        let mut y = 1 + lines / 2;
        const HEIGHT: usize = 10;
        if curs_row + 1 >= y.saturating_sub(1) && curs_row < y + HEIGHT {
            y = y.saturating_sub(HEIGHT);
        }
        let dlg_width = columns.saturating_sub(x + 1);
        let quote = |s: &str| mc_text::truncate_right(&format!("\"{s}\""), dlg_width.saturating_sub(7));
        self.show_dialog(ReplacePrompt {
            from: quote(from),
            to: quote(to),
            answer: 0,
            y,
            x,
        });
        cx.notify();
    }

    fn replace_prompt_done(&mut self, answer: usize, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.edit_search.options;
        let Some((start, found, at)) = self.screen_search().and_then(|search| search.next.clone()) else {
            self.set_replace_run(None);
            return;
        };
        let _ = start;
        match answer {
            // Replace / All.
            0 | 1 => {
                if answer == 1
                    && let Some(run) = self.screen_search_mut().and_then(|search| search.run.as_mut())
                {
                    run.all = true;
                }
                self.replace_one(found, window, cx);
                self.replace_step(window, cx);
            }
            // Skip: на знак далі.
            2 => {
                let next = if options.backwards() {
                    found.start.saturating_sub(1)
                } else {
                    found.start + 1
                };
                self.set_search_next(Some((next, found, at)));
                self.replace_step(window, cx);
            }
            _ => {
                self.set_replace_run(None);
                self.clear_found(cx);
            }
        }
        cx.notify();
    }
}

impl crate::dialog::Dialog for SearchDialog {
    fn context(&self) -> &'static str {
        "editsearch"
    }

    /// Поле(я), група типів, прапорці, кнопки — порядок `quick_dialog`;
    /// перша кнопка — типова, остання — Cancel.
    fn widgets(&self) -> Vec<Widget> {
        let mut widgets: Vec<Widget> = (0..self.inputs.len()).map(Widget::field).collect();
        widgets.push(Widget::radio(S_TYPE, TYPES, self.options.kind));
        widgets.extend(self.checks().iter().map(|&i| Widget::check(S_CHECK + i, CHECKS[i])));
        let buttons = self.buttons();
        for (i, label) in buttons.iter().enumerate() {
            let button = Widget::button(S_BUTTON + i, *label);
            widgets.push(if i == 0 {
                button.default()
            } else if i + 1 == buttons.len() {
                button.cancel()
            } else {
                button
            });
        }
        widgets
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        self.inputs.get_mut(id)
    }

    fn chosen(&mut self, _: WidgetId, item: usize, _: &mut crate::dialog::DialogCx) {
        self.options.kind = item;
    }

    fn toggled(&mut self, id: WidgetId, _: &mut crate::dialog::DialogCx) {
        if let Some(check) = id.checked_sub(S_CHECK).and_then(|i| self.options.checks.get_mut(i)) {
            *check = !*check;
        }
    }

    fn pressed(&mut self, id: WidgetId, _: &mut crate::dialog::DialogCx) -> DialogKey {
        self.button = id.saturating_sub(S_BUTTON);
        DialogKey::Pass
    }

    fn fields(&self) -> Vec<&Input> {
        self.inputs.iter().collect()
    }

    /// Тіло quick-діалогу: поле(я), лінія, радіо й прапорці двома колонками,
    /// лінія, кнопки.
    fn render(&self, rcx: &crate::dialog::RenderCx) -> crate::dialog::DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let width = (DIALOG_COLS - 6).min(rcx.columns.saturating_sub(6)).max(20);
        let labels: &[&str] = if self.replace { &["Enter search string:", "Enter replacement string:"] } else { &["Enter search string:"] };
        let mut body = div().flex().flex_col();
        for (i, label) in labels.iter().enumerate() {
            body = body.child(rcx.text(pad_right(label, width), theme.dialog, Some(width))).child(rcx.field(i, &self.inputs[i], width, &theme));
        }
        // `quick_dialog`: друга колонка — з `x1 + width2 + 1`, де
        // `width2 = (cols - 7) / 2`.
        let half = (DIALOG_COLS - 7) / 2 + 1;
        let mut radio = div().flex().flex_col().flex_none().w(m.width_of(half));
        for i in 0..TYPES.len() {
            radio = radio.child(rcx.radio_item(S_TYPE, i, half - 1, &theme));
        }
        let mut checks = div().flex().flex_col();
        for &i in self.checks() {
            checks = checks.child(rcx.checkbox(S_CHECK + i, self.options.checks[i], &theme));
        }
        let buttons: Vec<WidgetId> = (0..self.buttons().len()).map(|i| S_BUTTON + i).collect();
        let body = body
            .child(mc_widget::separator(width, theme.dialog, m))
            .child(div().flex().child(radio).child(checks))
            .child(mc_widget::separator(width, theme.dialog, m))
            .child(rcx.button_row(&buttons, width, &theme))
            .into_any_element();
        crate::dialog::DialogView::new(self.title(), width, body)
    }

    fn finish(self: Box<Self>, end: crate::dialog::DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        if end == crate::dialog::DialogEnd::Done {
            shell.search_dialog_done(*self, window, cx);
        }
    }

    crate::dialog::dialog_any!();
}

impl ReplacePrompt {
    /// Ширина вмісту «Confirm replace» (`quick_dialog` з `cols = -1`).
    fn width(&self) -> usize {
        let buttons: Vec<(&str, bool)> = PROMPT_BUTTONS.iter().enumerate().map(|(i, l)| (*l, i == 0)).collect();
        mc_widget::buttons_width(&buttons).max(mc_text::display_width(&self.from)).max(mc_text::display_width(&self.to)).max(mc_text::display_width("Replace with:"))
    }
}

impl crate::dialog::Dialog for ReplacePrompt {
    fn context(&self) -> &'static str {
        "editsearch"
    }

    /// `[< Replace >]`, `[ All ]`, `[ Skip ]`, `[ Cancel ]`.
    fn widgets(&self) -> Vec<Widget> {
        PROMPT_BUTTONS
            .iter()
            .enumerate()
            .map(|(i, label)| match i {
                0 => Widget::button(i, *label).default(),
                3 => Widget::button(i, *label).cancel(),
                _ => Widget::button(i, *label),
            })
            .collect()
    }

    fn pressed(&mut self, id: WidgetId, _: &mut crate::dialog::DialogCx) -> DialogKey {
        self.answer = id;
        DialogKey::Pass
    }

    fn render(&self, rcx: &crate::dialog::RenderCx) -> crate::dialog::DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let width = self.width().min(rcx.columns.saturating_sub(6)).max(20);
        let body = div()
            .flex()
            .flex_col()
            .child(rcx.text(pad_right(&self.from, width), theme.dialog, Some(width)))
            .child(rcx.text(pad_right("Replace with:", width), theme.dialog, Some(width)))
            .child(rcx.text(pad_right(&self.to, width), theme.dialog, Some(width)))
            .child(mc_widget::separator(width, theme.dialog, m))
            .child(rcx.button_row(&[0, 1, 2, 3], width, &theme))
            .into_any_element();
        // «Confirm replace» стоїть там, куди його поставив редактор.
        crate::dialog::DialogView::new("Confirm replace", width, body).at(crate::dialog::Place::At(self.x, self.y))
    }

    fn finish(self: Box<Self>, end: crate::dialog::DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        let answer = if end == crate::dialog::DialogEnd::Done { self.answer } else { 3 };
        shell.replace_prompt_done(answer, window, cx);
    }

    crate::dialog::dialog_any!();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SO-4.7: вираз, що не зібрався, — помилка з її текстом, а не стала.
    #[test]
    fn compile_віддає_текст_помилки() {
        let options = SearchOptions { kind: 1, checks: [false; 6] };
        let err = compile("(", &options).expect_err("незакрита дужка");
        assert!(!err.is_empty());
        assert!(compile("a+", &options).is_ok());
    }

    fn opts(kind: usize) -> SearchOptions {
        SearchOptions {
            kind,
            checks: [false; 6],
        }
    }

    #[test]
    fn чотири_типи_пошуку() {
        let text = b"The quick brown fox. fox_1 FOX";
        let o = opts(0);
        let re = compile("fox", &o).unwrap();
        assert_eq!(find(&re, text, &o, 0, 0, text.len()), Some(16..19));
        assert_eq!(find(&re, text, &o, 17, 0, text.len()), Some(21..24));
        let mut whole = opts(0);
        whole.checks[3] = true;
        assert_eq!(find(&re, text, &whole, 17, 0, text.len()), Some(27..30));
        let re = compile("q.*k", &opts(1)).unwrap();
        assert_eq!(find(&re, text, &opts(1), 0, 0, text.len()), Some(4..9));
        // Байти й рядок у лапках разом: «f», «o», «x».
        let re = compile("66 6f \"x\"", &opts(2)).unwrap();
        assert_eq!(find(&re, text, &opts(2), 0, 0, text.len()), Some(16..19));
        let re = compile("62 72", &opts(2)).unwrap();
        assert_eq!(find(&re, text, &opts(2), 0, 0, text.len()), Some(10..12));
        let re = compile("b*n", &opts(3)).unwrap();
        assert_eq!(find(&re, text, &opts(3), 0, 0, text.len()), Some(10..15));
    }

    #[test]
    fn назад_і_заміна_з_групами() {
        let text = b"a1 a2 a3";
        let mut o = opts(1);
        o.checks[1] = true;
        let re = compile("a(\\d)", &o).unwrap();
        assert_eq!(find(&re, text, &o, 5, 0, text.len()), Some(3..5));
        assert_eq!(replacement(&re, text, &(3..5), "<\\1>", &o), "<2>");
    }
}
