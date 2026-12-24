//! Діалог Find File за `find_parameters` (`mc/src/filemanager/find.c:564`).
//!
//! Розкладка MC: 68 колонок, «Start at:», прапорець і поле ігнорованих
//! каталогів, лінія, дві колонки — ім'я з його прапорцями ліворуч і вміст зі
//! своїми праворуч, лінія, `[< OK >] [ Cancel ]`. Кнопки `Tree` немає — дерево
//! каталогів обрізане в PRD; прапорців «All charsets» теж (SPEC §26.1).

use super::*;
use crate::dialog::{DialogCx, DialogEnd, DialogKey, RenderCx};
use crate::dialog_base::{Widget, WidgetId};

/// Ширина вмісту діалогу: `cols = 68` мінус відступ `x1 = 3` з обох боків.
pub(crate) const FIND_WIDTH: usize = 68 - 6;

/// Віджети в порядку створення — у ньому ж ходить фокус.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FindItem {
    Start,
    IgnoreEnable,
    Ignore,
    Name,
    Content,
    Recursive,
    Follow,
    Patterns,
    NameCase,
    SkipHidden,
    WholeWords,
    Regex,
    ContentCase,
    FirstHit,
    Ok,
    Cancel,
}

pub(crate) const FIND_ORDER: [FindItem; 16] = [
    FindItem::Start,
    FindItem::IgnoreEnable,
    FindItem::Ignore,
    FindItem::Name,
    FindItem::Content,
    FindItem::Recursive,
    FindItem::Follow,
    FindItem::Patterns,
    FindItem::NameCase,
    FindItem::SkipHidden,
    FindItem::WholeWords,
    FindItem::Regex,
    FindItem::ContentCase,
    FindItem::FirstHit,
    FindItem::Ok,
    FindItem::Cancel,
];

/// Стан відкритого діалогу.
pub(crate) struct FindSetup {
    pub(crate) start: Input,
    pub(crate) ignore: Input,
    pub(crate) name: Input,
    pub(crate) content: Input,
    pub(crate) options: mc_config::Find,
    /// Віджет, на якому фокус при показі: поле імені, а після хибної
    /// регулярки — поле з нею.
    pub(crate) focus: FindItem,
}

/// Номер віджета — місце в `FIND_ORDER`.
fn find_id(item: FindItem) -> WidgetId {
    FIND_ORDER.iter().position(|i| *i == item).unwrap_or(0)
}

/// Підпис прапорця.
fn find_label(item: FindItem) -> &'static str {
    match item {
        FindItem::IgnoreEnable => "Ena&ble ignore directories:",
        FindItem::Recursive => "&Find recursively",
        FindItem::Follow => "Follow s&ymlinks",
        FindItem::Patterns => "&Using shell patterns",
        FindItem::NameCase => "Cas&e sensitive",
        FindItem::SkipHidden => "S&kip hidden",
        FindItem::WholeWords => "&Whole words",
        FindItem::Regex => "Re&gular expression",
        FindItem::ContentCase => "Case sens&itive",
        FindItem::FirstHit => "Fir&st hit",
        _ => "",
    }
}

impl FindSetup {
    /// Недоступні віджети — як `find_toggle_enable_*` (`find.c:432`): опції
    /// імені без імені, опції вмісту без вмісту, поле ігнорованих без
    /// прапорця.
    fn enabled(&self, item: FindItem) -> bool {
        match item {
            FindItem::Ignore => self.options.ignore_dirs_enable,
            FindItem::Patterns | FindItem::NameCase => !self.name.value().is_empty(),
            FindItem::WholeWords
            | FindItem::Regex
            | FindItem::ContentCase
            | FindItem::FirstHit => !self.content.value().is_empty(),
            _ => true,
        }
    }

    /// Прапорець віджета або `None`, якщо це не прапорець.
    fn flag(&mut self, item: FindItem) -> Option<&mut bool> {
        let o = &mut self.options;
        Some(match item {
            FindItem::IgnoreEnable => &mut o.ignore_dirs_enable,
            FindItem::Recursive => &mut o.recursive,
            FindItem::Follow => &mut o.follow_symlinks,
            FindItem::Patterns => &mut o.shell_patterns,
            FindItem::NameCase => &mut o.name_case_sensitive,
            FindItem::SkipHidden => &mut o.skip_hidden,
            FindItem::WholeWords => &mut o.whole_words,
            FindItem::Regex => &mut o.content_regex,
            FindItem::ContentCase => &mut o.content_case_sensitive,
            FindItem::FirstHit => &mut o.first_hit,
            _ => return None,
        })
    }

    fn input_of(&mut self, item: FindItem) -> Option<&mut Input> {
        match item {
            FindItem::Start => Some(&mut self.start),
            FindItem::Ignore => Some(&mut self.ignore),
            FindItem::Name => Some(&mut self.name),
            FindItem::Content => Some(&mut self.content),
            _ => None,
        }
    }

    /// Запит із полів і прапорців (`find_parameters`, `find.c:760`).
    pub(crate) fn query(&self, expand: impl Fn(&str) -> mc_vfs::VfsPath) -> mc_find::Query {
        let o = &self.options;
        mc_find::Query {
            start: expand(self.start.value()),
            name_mask: self.name.value().to_string(),
            shell_patterns: o.shell_patterns,
            name_case_sensitive: o.name_case_sensitive,
            recursive: o.recursive,
            follow_symlinks: o.follow_symlinks,
            skip_hidden: o.skip_hidden,
            ignore_dirs: if o.ignore_dirs_enable {
                self.ignore
                    .value()
                    .split(':')
                    .filter(|d| !d.is_empty())
                    .map(str::to_string)
                    .collect()
            } else {
                Vec::new()
            },
            content: self.content.value().to_string(),
            content_regex: o.content_regex,
            content_case_sensitive: o.content_case_sensitive,
            whole_words: o.whole_words,
            first_hit: o.first_hit,
        }
    }
}

impl McShell {
    pub(crate) fn find(&mut self, _: &Find, _w: &mut Window, cx: &mut Context<Self>) {
        let options = self.conf.config().find.clone();
        self.show_dialog(FindSetup {
            // `in_start_dir` — останній запис історії (`INPUT_LAST_TEXT`,
            // `find.c:205`, R-88); без історії поле порожнє, а порожнє — це
            // `.`, каталог панелі (`find.c:783`).
            start: self.history_input("", FIND_WIDTH, "start").last_text(),
            ignore: self.history_input(options.ignore_dirs.clone(), FIND_WIDTH, "ignoredirs"),
            name: self.history_input("", 30, "name").last_text(),
            content: self.history_input("", 30, "mc.shared.search").last_text(),
            options,
            focus: FindItem::Name,
        });
        cx.notify();
    }

    /// Enter у діалозі. Неправильна регулярка лишає діалог відкритим і
    /// показує помилку поверх нього (`MSG_VALIDATE`, `find.c:506`).
    fn find_ok(&mut self, setup: FindSetup, cx: &mut Context<Self>) {
        // Пошук іде через провайдер: `.` — каталог панелі, хоч в архіві, хоч
        // на сервері; шлях VFS (`sftp://…`, `…/utar://…`) — як є.
        let cwd = self.list(self.active).cwd.clone();
        // Початковий каталог з хибною адресою — помилка, діалог лишається, а
        // не пошук у каталозі панелі (codeReview260929 #82).
        let start = setup.start.value().trim().to_string();
        let start = if start.is_empty() || start == "." { Ok(cwd.clone()) } else { self.resolve_user_path(&start, &cwd, crate::paths::Absolute::Local) };
        let start = match start {
            Ok(start) => start,
            Err(bad) => {
                self.show_dialog(setup);
                self.modals.error(bad.to_string());
                cx.notify();
                return;
            }
        };
        let query = setup.query(|_| start.clone());
        if let Err(bad) = query.validate() {
            let mut setup = setup;
            setup.focus = match bad {
                mc_find::BadRegex::Name => FindItem::Name,
                mc_find::BadRegex::Content => FindItem::Content,
            };
            self.show_dialog(setup);
            self.modals.error("Malformed regular expression");
            cx.notify();
            return;
        }
        // `find_save_options`: опції запам'ятовуються.
        let find = mc_config::Find {
            ignore_dirs: setup.ignore.value().to_string(),
            ..setup.options.clone()
        };
        self.conf_update(|config| config.find = find, cx);
        let again = FindParams {
            start: setup.start.value().to_string(),
            ignore: setup.ignore.value().to_string(),
            name: setup.name.value().to_string(),
            content: setup.content.value().to_string(),
            options: setup.options.clone(),
        };
        self.start_find(query, again, cx);
    }
}

impl crate::dialog::Dialog for FindSetup {
    fn context(&self) -> &'static str {
        "finddialog"
    }

    /// Віджети в порядку `find_parameters`; недоступні — як
    /// `find_toggle_enable_*`.
    fn widgets(&self) -> Vec<Widget> {
        FIND_ORDER
            .iter()
            .map(|&item| {
                let id = find_id(item);
                let widget = match item {
                    FindItem::Start | FindItem::Ignore | FindItem::Name | FindItem::Content => Widget::field(id),
                    FindItem::Ok => Widget::button(id, "&OK").default(),
                    FindItem::Cancel => Widget::button(id, "&Cancel").cancel(),
                    _ => Widget::check(id, find_label(item)),
                };
                widget.enabled(self.enabled(item))
            })
            .collect()
    }

    fn initial_focus(&self) -> Option<WidgetId> {
        Some(find_id(self.focus))
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        self.input_of(*FIND_ORDER.get(id)?)
    }

    fn toggled(&mut self, id: WidgetId, _: &mut DialogCx) {
        if let Some(flag) = FIND_ORDER.get(id).and_then(|item| self.flag(*item)) {
            *flag = !*flag;
        }
    }

    fn fields(&self) -> Vec<&Input> {
        vec![&self.start, &self.ignore, &self.name, &self.content]
    }

    fn render(&self, rcx: &RenderCx) -> crate::dialog::DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let width = FIND_WIDTH;
        // `x2 = cols / 2 + 1` від краю діалогу — 32 від краю вмісту.
        let right = 68 / 2 + 1 - 3;
        let half = (68 - 7) / 2;
        let label = |text: &str, cols: usize| rcx.text(pad_right(text, cols), theme.dialog, Some(cols));
        let input = |item: FindItem, field: &Input, cols: usize| rcx.field(find_id(item), field, cols, &theme);
        let check = |item: FindItem, value: bool| rcx.checkbox(find_id(item), value, &theme);
        let pair = |left: AnyElement, right_part: Option<AnyElement>| {
            let mut row = div().flex().h(m.line_height).child(div().w(m.width_of(right)).flex_none().child(left));
            if let Some(right_part) = right_part {
                row = row.child(right_part);
            }
            row
        };
        let o = &self.options;
        let body = div()
            .flex()
            .flex_col()
            .child(label("Start at:", width))
            .child(input(FindItem::Start, &self.start, width))
            .child(check(FindItem::IgnoreEnable, o.ignore_dirs_enable))
            .child(input(FindItem::Ignore, &self.ignore, width))
            .child(separator(width, theme.dialog, m))
            .child(pair(label("File name:", half), Some(label("Content:", half))))
            .child(pair(input(FindItem::Name, &self.name, half), Some(input(FindItem::Content, &self.content, half))))
            .child(pair(check(FindItem::Recursive, o.recursive), Some(check(FindItem::WholeWords, o.whole_words))))
            .child(pair(check(FindItem::Follow, o.follow_symlinks), Some(check(FindItem::Regex, o.content_regex))))
            .child(pair(check(FindItem::Patterns, o.shell_patterns), Some(check(FindItem::ContentCase, o.content_case_sensitive))))
            .child(pair(check(FindItem::NameCase, o.name_case_sensitive), Some(check(FindItem::FirstHit, o.first_hit))))
            .child(pair(check(FindItem::SkipHidden, o.skip_hidden), None))
            .child(separator(width, theme.dialog, m))
            .child(rcx.button_row(&[find_id(FindItem::Ok), find_id(FindItem::Cancel)], width, &theme))
            .into_any_element();
        crate::dialog::DialogView::new("Find File", width, body).at(crate::dialog::Place::Center)
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        if end == DialogEnd::Done {
            shell.find_ok(*self, cx);
        }
    }

    crate::dialog::dialog_any!();
}

/// Рядок списку результатів: рядок каталогу або знахідка в ньому.
pub(crate) struct ResultRow {
    pub(crate) text: String,
    pub(crate) dir: mc_vfs::VfsPath,
    pub(crate) hit: Option<mc_find::Hit>,
}

/// Поля діалогу пошуку, з якими його відкрити знову (`Again`).
#[derive(Clone)]
pub(crate) struct FindParams {
    start: String,
    ignore: String,
    name: String,
    content: String,
    options: mc_config::Find,
}

/// Вікно результатів (`setup_gui`, `find.c:1621`).
pub(crate) struct FindResults {
    pub(crate) rows: Vec<ResultRow>,
    pub(crate) selected: usize,
    pub(crate) top: usize,
    pub(crate) found: usize,
    pub(crate) status: String,
    pub(crate) title: String,
    pub(crate) suspended: bool,
    pub(crate) finished: bool,
    pub(crate) cancel: mc_fileops::Cancel,
    pub(crate) again: FindParams,
    /// Каталог, з якого почато пошук: панелізовані імена — від нього.
    pub(crate) start_dir: mc_vfs::VfsPath,
    /// Скільки рядків списку видно — міряє рендер, потрібне для прокрутки.
    pub(crate) visible: std::cell::Cell<usize>,
    /// Чим знято: `Again` — знову діалог пошуку, інакше — Chdir.
    again_asked: bool,
}

impl FindResults {
    /// `insert_file` (`find.c:865`): коли каталог змінився, спершу рядок із
    /// ним самим, потім знахідка з відступом.
    fn push(&mut self, hit: mc_find::Hit) {
        let new_dir = self.rows.last().is_none_or(|row| row.dir != hit.dir);
        if new_dir {
            self.rows.push(ResultRow {
                text: hit.dir.display(),
                dir: hit.dir.clone(),
                hit: None,
            });
        }
        self.rows.push(ResultRow {
            text: hit.label(),
            dir: hit.dir.clone(),
            hit: Some(hit),
        });
        self.found += 1;
    }

    pub(crate) fn move_selection(&mut self, delta: isize, rows: usize) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() as isize - 1;
        self.selected = (self.selected as isize + delta).clamp(0, last) as usize;
        self.top = crate::modal::listbox_top(self.top, self.selected, rows.max(1));
    }

    /// Знахідка-файл під виділенням і, для пошуку за вмістом, рядок збігу:
    /// файл відкривається на ньому, як `find_do_view_edit` (`find.c:1403`,
    /// R-215).
    fn selected_hit(&self) -> Option<(mc_vfs::VfsPath, Option<crate::open::At>)> {
        let hit = self.rows.get(self.selected)?.hit.as_ref().filter(|hit| !hit.is_dir)?;
        let at = hit.line.map(|line| crate::open::At::Caret(mc_textfile::place::FilePlace::line_start(line.saturating_sub(1) as u64)));
        Some((hit.path(), at))
    }
}

/// Висота списку результатів: діалог `LINES - 4`, під список `lines - 10`.
pub(crate) fn results_rows(screen_rows: usize) -> usize {
    screen_rows.saturating_sub(14).max(1)
}

impl McShell {
    pub(crate) fn start_find(
        &mut self,
        query: mc_find::Query,
        again: FindParams,
        cx: &mut Context<Self>,
    ) {
        let cancel = mc_fileops::Cancel::new();
        let pattern = if query.name_mask.is_empty() {
            if query.shell_patterns { "*" } else { ".*" }.to_string()
        } else {
            query.name_mask.clone()
        };
        // `find_adjust_header` (`find.c:1476`).
        let title = if query.content.is_empty() {
            format!("Find File: \"{pattern}\"")
        } else {
            format!("Find File: \"{pattern}\". Content: \"{}\"", query.content)
        };
        let ticket = self.show_dialog(FindResults {
            rows: Vec::new(),
            selected: 0,
            top: 0,
            found: 0,
            status: "Searching".into(),
            title,
            suspended: false,
            finished: false,
            cancel: cancel.clone(),
            start_dir: query.start.clone(),
            again,
            visible: std::cell::Cell::new(1),
            again_asked: false,
        });

        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        // Шукає Opsbox на своєму хості (P-6.5); кнопки вікна — у його задачу.
        // Пошук довгий і має своє вікно, тож замітки очікування йому не
        // треба: сесію перевірено тут, далі — фоновим викликом.
        if self.session_ready(cx) {
            let cancel = cancel.clone();
            // Збій пошуку приходить у вікно знахідкою `Failed`.
            self.call(crate::targets::Target::Modal(ticket), crate::call::Call::background(), move |host| async move { crate::call::in_reply(host.operations().find(&query, cancel, tx)).await }, |_, _, _| {}, cx);
        }

        cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            while let Some(event) = rx.next().await {
                let alive = this.update(cx, |this, cx| {
                    // Події лише свого вікна — за квитком: після «Again» стара
                    // задача ще може слати знахідки, а вікно вже нового. Поки
                    // переглядач чи редактор відкриті з результатів, вікно
                    // відкладене, але пошук іде далі.
                    this.modals.with::<FindResults, _>(ticket, |results| {
                        match event {
                            mc_find::Found::Scanning(path) => {
                                if !results.suspended {
                                    results.status = format!("Searching {}", path.display());
                                }
                            }
                            mc_find::Found::Batch(batch) => {
                                for hit in batch {
                                    results.push(hit);
                                }
                            }
                            // `do_search`: «Finished» і, якщо були, скільки
                            // ігнорованих каталогів пропущено.
                            mc_find::Found::Finished { ignored, .. } => {
                                results.finished = true;
                                results.status = match ignored {
                                    0 => "Finished".into(),
                                    1 => "Finished (ignored 1 directory)".into(),
                                    n => format!("Finished (ignored {n} directories)"),
                                };
                            }
                            mc_find::Found::Failed(text) => {
                                results.finished = true;
                                results.status = text;
                            }
                        }
                    });
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Файл під виділенням у результатах — для F3/F4.
    /// Вікно результатів Find нагорі (`Some`) і що під виділенням: знахідка-файл
    /// з рядком збігу, якщо пошук ішов за вмістом, чи нічого (рядок
    /// каталогу, знахідка-каталог, порожній список — `MSG_NOT_HANDLED`, R-69).
    pub(crate) fn find_results_pick(&self) -> Option<Option<(mc_vfs::VfsPath, Option<crate::open::At>)>> {
        let results = self.modals.top_as::<FindResults>()?;
        Some(results.selected_hit())
    }

    /// Enter у результатах (`Chdir`): рядок каталогу — у каталог, знахідка —
    /// у її каталог і курсор на неї.
    fn find_chdir(&mut self, results: FindResults, cx: &mut Context<Self>) {
        if let Some(row) = results.rows.get(results.selected) {
            let select = row.hit.as_ref().map(|hit| std::ffi::OsString::from(&hit.name));
            self.load_and_select(self.active, row.dir.clone(), select, cx);
        }
        cx.notify();
    }

    /// `Again`: діалог пошуку з полями цього пошуку.
    fn find_again(&mut self, a: FindParams, cx: &mut Context<Self>) {
        self.show_dialog(FindSetup {
            start: self.history_input(a.start, FIND_WIDTH, "start"),
            ignore: self.history_input(a.ignore, FIND_WIDTH, "ignoredirs"),
            name: self.history_input(a.name, 30, "name"),
            content: self.history_input(a.content, 30, "mc.shared.search"),
            options: a.options,
            focus: FindItem::Name,
        });
        cx.notify();
    }
}

/// Віджети вікна результатів: список і кнопки двома рядами
/// (`find_calc_button_locations`).
const R_LIST: WidgetId = 0;
const R_CHDIR: WidgetId = 1;
const R_AGAIN: WidgetId = 2;
const R_SUSPEND: WidgetId = 3;
const R_QUIT: WidgetId = 4;
const R_PANELIZE: WidgetId = 5;
const R_VIEW: WidgetId = 6;
const R_EDIT: WidgetId = 7;

impl FindResults {
    /// `Suspend` / `Continue` (`start_stop`, `find.c:1575`).
    fn suspend(&mut self) {
        if !self.finished {
            self.suspended = !self.suspended;
            self.cancel.set_suspended(self.suspended);
            self.status = if self.suspended { "Stopped" } else { "Searching" }.into();
        }
    }
}

impl crate::dialog::Dialog for FindResults {
    fn context(&self) -> &'static str {
        "findresults"
    }

    /// Quit — скасування; Suspend, Panelize, View і Edit лишають вікно.
    fn widgets(&self) -> Vec<Widget> {
        vec![
            Widget::list(R_LIST),
            Widget::button(R_CHDIR, "&Chdir").default(),
            Widget::button(R_AGAIN, "&Again"),
            Widget::button(R_SUSPEND, if self.suspended { "Con&tinue" } else { "S&uspend" }).stays(),
            Widget::button(R_QUIT, "&Quit").cancel(),
            Widget::button(R_PANELIZE, "Pane&lize").stays(),
            Widget::button(R_VIEW, "&View - F3").stays(),
            Widget::button(R_EDIT, "&Edit - F4").stays(),
        ]
    }

    /// Стрілки й сторінкові клавіші списку (`WListbox`): сторінка — висота
    /// списку без рядка.
    fn list_key(&mut self, _: WidgetId, keystroke: &gpui::Keystroke, _: &mut DialogCx) -> DialogKey {
        let rows = self.visible.get();
        let page = rows.saturating_sub(1).max(1) as isize;
        match keystroke.key.as_str() {
            "up" => self.move_selection(-1, rows),
            "down" => self.move_selection(1, rows),
            "pageup" => self.move_selection(-page, rows),
            "pagedown" => self.move_selection(page, rows),
            "home" => self.move_selection(isize::MIN / 2, rows),
            "end" => self.move_selection(isize::MAX / 2, rows),
            _ => return DialogKey::Pass,
        }
        DialogKey::Taken
    }

    /// View, Edit і Panelize беруть файл чи знахідки з верхнього вікна
    /// самі — їм дію пропущено.
    fn action(&mut self, action: &dyn gpui::Action, _: &mut DialogCx) -> DialogKey {
        let any = action.as_any();
        if any.is::<FindSuspend>() {
            self.suspend();
            DialogKey::Taken
        } else if any.is::<FindAgain>() {
            self.again_asked = true;
            DialogKey::Done
        } else {
            DialogKey::Pass
        }
    }

    fn pressed(&mut self, id: WidgetId, cx: &mut DialogCx) -> DialogKey {
        match id {
            R_AGAIN => self.again_asked = true,
            R_SUSPEND => self.suspend(),
            R_PANELIZE => cx.after(|shell, window, cx| shell.panelize(&Panelize::default(), window, cx)),
            R_VIEW => cx.after(|shell, window, cx| shell.view(&View, window, cx)),
            R_EDIT => cx.after(|shell, window, cx| shell.edit(&Edit, window, cx)),
            _ => {}
        }
        DialogKey::Pass
    }

    /// Рядок мишею — вибір; подвійний клік — Chdir.
    fn click_row(&mut self, index: usize, clicks: usize, cx: &mut DialogCx) -> DialogKey {
        cx.set_focus(R_LIST);
        self.selected = index;
        if clicks >= 2 { DialogKey::Done } else { DialogKey::Taken }
    }

    fn wheel(&mut self, _: usize, up: bool, _: &mut DialogCx) -> DialogKey {
        self.move_selection(if up { -1 } else { 1 }, self.visible.get());
        DialogKey::Taken
    }

    fn render(&self, rcx: &RenderCx) -> crate::dialog::DialogView {
        // Результати — `COLS - 16` завширшки (`setup_gui`).
        let width = rcx.columns.saturating_sub(22);
        let rows = results_rows(rcx.rows);
        let body = rcx.shell.render_find_results(self, width, rows, rcx);
        crate::dialog::DialogView::new(self.title.clone(), width, body).at(crate::dialog::Place::Center).keyed(rows)
    }

    /// Chdir чи Again; скасування — і пошуку.
    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        self.cancel.cancel();
        match end {
            DialogEnd::Done if self.again_asked => shell.find_again(self.again, cx),
            DialogEnd::Done => shell.find_chdir(*self, cx),
            DialogEnd::Cancelled | DialogEnd::Dismissed => {}
        }
    }

    crate::dialog::dialog_any!();
}

impl McShell {
    fn render_find_results(&self, results: &FindResults, width: usize, rows: usize, rcx: &RenderCx) -> AnyElement {
        let theme = &rcx.theme(false);
        let m = &self.metrics;
        results.visible.set(rows);
        // Список стоїть на `x = 2`, на колонку лівіше за вміст, і на дві
        // ширший: колонки 0 і остання порожні, текст — з колонки 1
        // (`listbox_draw`).
        let mut list = div().flex().flex_col().flex_none().ml(-m.cell_width);
        for row in 0..rows {
            let index = results.top + row;
            let style = if index == results.selected && !results.rows.is_empty() {
                if rcx.focused(R_LIST) { theme.listbox_focus } else { theme.dialog_focus }
            } else {
                theme.dialog
            };
            let text = results
                .rows
                .get(index)
                .map(|r| mc_text::truncate_middle(&r.text, width))
                .unwrap_or_default();
            let line = self.text(format!(" {} ", pad_right(&text, width)), style, Some(width + 2));
            list = list.child(if index < results.rows.len() { rcx.row(line, index) } else { line });
        }
        let list = rcx.wheel(list, 0);
        // Смуга прокручування — на правій рамці.
        let len = results.rows.len();
        let mut scrollbar = div().absolute().top_0().left(m.width_of(width + 1));
        if len > rows && rows > 2 {
            let star = 1 + results.selected * (rows - 2) / len;
            for row in 0..rows {
                let mark = if row == 0 && results.top > 0 {
                    Some("^")
                } else if row == rows - 1 && results.top + rows != len {
                    Some("v")
                } else if row == star && row > 0 && row < rows - 1 {
                    Some("*")
                } else {
                    None
                };
                scrollbar = scrollbar.child(div().h(m.line_height).when_some(mark, |d, mark| {
                    d.child(self.text(mark.to_string(), theme.dialog, Some(1)))
                }));
            }
        }
        // Кнопки — `find_calc_button_locations` (`find.c:1450`): довжина —
        // ширина тексту з `&` плюс 3, у типової ще 2.
        let len_of = |label: &str, default: bool| {
            mc_text::display_width(label) + 3 + if default { 2 } else { 0 }
        };
        let cols = width + 6;
        let widgets = crate::dialog::Dialog::widgets(results);
        let place = |ids: &[WidgetId]| {
            let total: usize = ids
                .iter()
                .filter_map(|id| crate::dialog_base::find(&widgets, *id))
                .map(|widget| {
                    let (label, default) = widget.button_face();
                    len_of(label, default)
                })
                .sum::<usize>()
                + ids.len()
                - 1;
            let x = (cols.saturating_sub(total) / 2).saturating_sub(3);
            rcx.button_row_at(ids, x, theme)
        };
        div()
            .flex()
            .flex_col()
            .child(div().relative().flex_none().child(list).child(scrollbar))
            .child(separator(width, theme.dialog, m))
            // Мітки — з колонки 4 діалогу, на одну правіше за вміст.
            .child(self.text(
                pad_right(&format!(" Found: {}", results.found), width),
                theme.dialog,
                Some(width),
            ))
            .child(self.text(
                pad_right(
                    &format!(" {}", mc_text::truncate_middle(&results.status, cols - 8)),
                    width,
                ),
                theme.dialog,
                Some(width),
            ))
            .child(separator(width, theme.dialog, m))
            .child(place(&[R_CHDIR, R_AGAIN, R_SUSPEND, R_QUIT]))
            .child(place(&[R_PANELIZE, R_VIEW, R_EDIT]))
            .into_any_element()
    }
}
