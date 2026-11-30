//! Екрани: перегляд, редактор, diff, термінал (§3.2, §16, §18, §19, §20).
//!
//! Файловий менеджер — нульовий екран, він не закривається (F-12.3).

use super::*;

mod stack;
pub(crate) use stack::Screens;

impl McShell {
    /// Поріг «File is too large» — один для будь-якого табору й місця
    /// (`filesize_threshold`, SPEC instant-open FO-10.1).
    pub(crate) fn edit_threshold(&self) -> u64 {
        self.conf.config().editor.filesize_threshold()
    }
}

/// Екрани Code layer (B-086): панелі й файли. Shell layer — окремо,
/// `McShell::shown_shell`.
pub(crate) enum Screen {
    Panels,
    /// Порівняння двох файлів (§20).
    Diff(Box<DiffState>),
    /// Файл: перегляд чи редагування (§18, §19, I-3.3b).
    File(Box<crate::views::FileScreen>),
}

/// Крок закриття екрана (EN-14.1).
pub(crate) enum CloseStep {
    /// Закрито.
    Closed,
    /// Спитати; продовження діалогу належить екрану: закриває його або
    /// лишає («лишитися» скасовує й вихід).
    Ask(Box<dyn crate::dialog::Dialog>),
    /// Триває: запис після «Save before close?» Yes; закриття — коли він
    /// скінчиться.
    Pending,
    /// Зайнятий: Diff пише злиття.
    Busy,
}

/// Що каже зайнятий екран і закриттю, і виходу (EN-14.2).
pub(crate) const BUSY_TEXT: &str = "A merge is still being written";

impl Screen {
    /// Без рішення людини екран не закривається: змінений файл, злите в
    /// переглядачі різниць, зайнятий злиттям Diff. Запит без побічних дій —
    /// для виходу й закриття вікна.
    pub(crate) fn needs_decision(&self, cx: &Context<McShell>) -> bool {
        match self {
            // Буфер стоїть ще в іншому пункті (bigjob screen-cache EK-3.4):
            // закриття лише прибирає пункт, вирішувати нічого.
            Screen::File(file) => file.closing_loses(cx),
            Screen::Diff(state) => state.is_merged() || state.buffer.is_some() || state.busy,
            Screen::Panels => false,
        }
    }
}

/// «Choose syntax highlighting» (`syntax.c`): `LIST_LINES`, `MAX_ENTRY_LEN`,
/// `N_DFLT_ENTRIES`.
pub(crate) const SYNTAX_TITLE: &str = "Choose syntax highlighting";
const SYNTAX_LIST_LINES: usize = 14;
const SYNTAX_ENTRY_LEN: usize = 40;
const SYNTAX_DEFAULT_ENTRIES: usize = 2;

impl McShell {
    pub(crate) fn screen(&self) -> &Screen {
        self.screens.active()
    }

    pub(crate) fn screen_mut(&mut self) -> &mut Screen {
        self.screens.active_mut()
    }

    /// Відкриває новий екран і робить його активним (F-12.1); повертає його
    /// номер.
    pub(crate) fn push_screen(&mut self, screen: Screen) -> u64 {
        let id = self.screens.push(screen);
        self.shelve_find_results();
        id
    }

    /// Результати Find, з яких відкрито активний екран (F3/F4 з них), на
    /// час його показу відкладаються: вони верхні в стеку в мить відкриття
    /// і повертаються, коли закривається саме цей екран (`close_screen`).
    pub(crate) fn shelve_find_results(&mut self) {
        if self.screens.panels_shown() || !self.modals.top_is::<crate::find_dialog::FindResults>() {
            return;
        }
        if let Some(ticket) = self.modals.top_ticket() {
            self.modals.shelve(ticket, self.screens.active_id());
        }
    }

    // Об'єкт екранів (bigjob screen-cache EK-3.1): стек закритий для решти
    // `mc_shell`, усі звертаються до екранів лише цими методами.

    /// Номер активного екрана.
    pub(crate) fn active_screen(&self) -> u64 {
        self.screens.active_id()
    }

    /// Екран `id` ще відкритий.
    pub(crate) fn screen_open(&self, id: u64) -> bool {
        self.screens.contains(id)
    }

    /// Показати екран `id`; закритого — нічого.
    pub(crate) fn activate_screen(&mut self, id: u64) -> stack::Activated {
        self.screens.activate(id)
    }

    /// Показати панелі.
    pub(crate) fn activate_panels(&mut self) -> stack::Activated {
        self.screens.show_panels()
    }

    /// Зараз видно панелі.
    pub(crate) fn panels_shown(&self) -> bool {
        self.screens.panels_shown()
    }

    /// Кількість екранів, крім панелей.
    pub(crate) fn code_screen_count(&self) -> usize {
        self.screens.len() - 1
    }

    /// Усі екрани з номерами, панелі — першими.
    pub(crate) fn screens_with_ids(&self) -> impl DoubleEndedIterator<Item = (u64, &Screen)> {
        self.screens.with_ids()
    }

    pub(crate) fn all_screens(&self) -> impl DoubleEndedIterator<Item = &Screen> + ExactSizeIterator {
        self.screens.iter()
    }

    pub(crate) fn all_screens_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Screen> + ExactSizeIterator {
        self.screens.iter_mut()
    }

    /// Екран `id`.
    pub(crate) fn screen_by_id(&self, id: u64) -> Option<&Screen> {
        self.screens.index_of(id).and_then(|index| self.screens.get(index))
    }

    pub(crate) fn screen_by_id_mut(&mut self, id: u64) -> Option<&mut Screen> {
        self.screens.index_of(id).and_then(|index| self.screens.get_mut(index))
    }

    /// Нова сесія (OP-6.4): усі екрани — геть лише з локальними наслідками.
    pub(crate) fn drop_all_screens(&mut self, cx: &mut Context<Self>) {
        for screen in self.screens.clear() {
            self.screen_dropped(screen, cx);
        }
    }

    /// Індекс екрана з номером `id`, якщо він ще відкритий.
    pub(crate) fn screen_index(&self, id: u64) -> Option<usize> {
        self.screens.index_of(id)
    }

    /// Екран знято не закриттям, а скиданням сесії (OP-6.4): лише локальні
    /// наслідки — мовний сервер.
    pub(crate) fn screen_dropped(&mut self, mut screen: Screen, cx: &mut Context<Self>) {
        self.release_screen(&mut screen, false, cx);
    }

    /// Один перелік відпускання екрана (EN-14.1): мовний сервер — завжди; `closing` — ще й те, що живе в сесії Opsbox:
    /// репліка документа й переглядач фільтра (`forgetFilter`). На скиданні
    /// сесії їх не закривають (§0.4, п. 3): це робить кінець сесії в Opsbox.
    fn release_screen(&mut self, screen: &mut Screen, closing: bool, cx: &mut Context<Self>) {
        let Screen::File(file) = screen else { return };
        if !closing {
            return;
        }
        // Екран — кеш пункту списку сесії: закрито екран — закрито пункт
        // (bigjob screen-cache EK-3.4). Без з'єднання — у черзі сесії.
        if let Some(close) = file.close_entry(false, None) {
            cx.spawn(async move |_, _| close.await).detach();
        }
        // Переглядач виводу команди закрито: команда зупиняється, файл виводу
        // й копії — геть (EN-5.2); без з'єднання — у черзі сесії.
        if let Some(filter) = &file.filter {
            filter.forget();
        }
    }

    /// Закриває екран `id`, активний він чи ні (OP-4.4).
    pub(crate) fn close_screen_id(&mut self, closed_id: u64, cx: &mut Context<Self>) {
        // Назад туди, звідки прийшли: панелі, інший файл (SPEC §35.3) —
        // це робить сам стек.
        let Some(mut closed) = self.screens.remove(closed_id) else {
            return;
        };
        self.release_screen(&mut closed, true, cx);
        // Редактор міг змінити правила підсвітки (`edit_fhl_cmd`).
        if matches!(&closed, Screen::File(file) if file.editor().is_some()) {
            self.reload_rules();
        }
        // Редактор, відкритий з переглядача різниць, міг змінити файл.
        if let Screen::Diff(_) = self.screen() {
            self.diff_refresh(self.screens.active_id(), None, false, cx);
        }
        // Переглядач чи редактор, відкриті з результатів пошуку, повертають
        // до них: відкладене на цей екран — знову на стек.
        self.modals.unshelve(closed_id);
        if let Screen::File(file) = &closed {
            // Копія файла Pult на хості — відпускає її запобіжник разом з
            // екраном (OP-5.6, EN-4.4).
            // Вивід Run у Viewer: F3 — назад у Runs (SH-9.8).
            let log = self.session.shell.viewing_run().and_then(|id| self.session.shell.runs.get(id)).and_then(|run| run.log().cloned());
            if self.session.shell.return_to_main_log() && log.is_some() && log.as_deref() == file.path().as_local() {
                self.session.shell.set_viewing(None, false);
                self.show_shell_screen(crate::runs::ShellScreen::Runs);
            }
        }
    }

    pub(crate) fn screen_title(screen: &Screen) -> String {
        match screen {
            Screen::Panels => "File manager".into(),
            Screen::File(file) => file.title(),
            // `dview_get_title`: `Diff:` і обидві назви через ` | `.
            Screen::Diff(state) => format!(
                "Diff:{}{} | {}{}",
                if state.merged[0] { " (*) " } else { "     " },
                state.paths[0].display(),
                if state.merged[1] { " (*) " } else { "     " },
                state.paths[1].display()
            ),
        }
    }

    pub(crate) fn screen_next(&mut self, _: &ScreenNext, _w: &mut Window, cx: &mut Context<Self>) {
        self.screen_step(1, _w, cx);
    }

    pub(crate) fn screen_prev(&mut self, _: &ScreenPrev, _w: &mut Window, cx: &mut Context<Self>) {
        self.screen_step(-1, _w, cx);
    }

    /// Ctrl+] / Ctrl+[ — по колу серед екранів поточного шару: у Code — лише
    /// відкриті файли (до Panels веде F1), у Shell — Runs і Run screens.
    fn screen_step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        // Зі strip з командою — теж Shell layer: клавіші там його (ST-4.5).
        if let Some(shown) = self.session.shell.input_terminal() {
            let items = self.shell_items();
            let at = items.iter().position(|s| *s == shown).unwrap_or(0) as isize;
            let next = (at + delta).rem_euclid(items.len().max(1) as isize) as usize;
            if let Some(item) = items.get(next) {
                self.show_shell_screen(*item);
            }
        } else {
            let files: Vec<usize> = (1..self.screens.len()).collect();
            if files.is_empty() {
                return;
            }
            let next = match files.iter().position(|i| *i == self.screens.active_index()) {
                Some(at) => files[(at as isize + delta).rem_euclid(files.len() as isize) as usize],
                None if delta > 0 => files[0],
                None => files[files.len() - 1],
            };
            self.switch_screen(next, window, cx);
            cx.notify();
            return;
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Фокус — активному екрану: редактору його редактор Zed, решті —
    /// оболонка. Фокус схованого редактора не доносив би клавіш ні до кого
    /// (Alt+`, Alt+{ / Alt+}). Виділення по сітці екрана — лише свого екрана.
    pub(crate) fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selection = None;
        // Strip з командою бере клавіатуру, як screen (ST-7.1): фокус —
        // оболонці, а не редактору над strip.
        if self.session.shell.input_terminal().is_some() {
            window.focus(&self.focus, cx);
            return;
        }
        match self.active_editor() {
            Some(state) => window.focus(&state.editor.focus_handle(cx), cx),
            None => window.focus(&self.focus, cx),
        }
    }

    /// `dialog_switch_list`: список-вікно «Screens» на дві третини екрана;
    /// екрани вставляються згори (`LISTBOX_APPEND_BEFORE`), тож останній
    /// відкритий — першим. Список лише екранів поточного шару: у Shell —
    /// shells; у Code — список відкритих файлів сесії (bigjob screen-cache
    /// EK-3.5), з екраном у вікні чи без, у порядку номерів, а за ним місцеві
    /// екрани (Diff, вивід команди). Список Pult питає щоразу й не зберігає.
    pub(crate) fn screen_list(&mut self, _: &ScreenList, window: &mut Window, cx: &mut Context<Self>) {
        // Без сесії — лише екрани вікна.
        if self.session.shell.input_terminal().is_none() && self.quiet().is_some() {
            let link = self.link_target();
            self.call_in(link, crate::call::Call::action().context("Cannot list the files of the session"), |host| host.list_entries(), |this, entries, window, cx| this.screen_list_now(entries, window, cx), window, cx);
            return;
        }
        self.screen_list_now(Vec::new(), window, cx);
    }

    /// Рядки Code layer у списку екранів: пункти списку сесії, далі екрани,
    /// яких у списку нема.
    pub(crate) fn code_rows(&self, entries: Vec<mc_session::document::EntryInfo>) -> Vec<CodeRow> {
        let mut rows: Vec<CodeRow> = entries.into_iter().map(|entry| {
            let screen = self.screen_of_entry(entry.entry);
            CodeRow::Entry(entry, screen)
        }).collect();
        for (id, _) in self.screens.with_ids().skip(1) {
            if !rows.iter().any(|row| matches!(row, CodeRow::Entry(_, Some(screen)) if *screen == id)) {
                rows.push(CodeRow::Screen(id));
            }
        }
        rows
    }

    fn screen_list_now(&mut self, entries: Vec<mc_session::document::EntryInfo>, window: &mut Window, cx: &mut Context<Self>) {
        let lines = self.screen_rows(window);
        let columns = self.window_columns(window);
        let cols = (columns * 2 / 3)
            .max(mc_text::display_width("Screens") + 4)
            .min(columns.saturating_sub(6));
        let width = cols.saturating_sub(2);
        // Знімок рядків, з яких складено підписи: дія бере екран чи пункт за
        // ним, а не зі свіжого списку (codeReview261008 #32).
        let (mut items, current, chosen): (Vec<String>, usize, Chosen) = match self.session.shell.input_terminal() {
            Some(shown) => {
                let mut entries = self.shell_items();
                let items = entries.iter().map(|s| self.shell_label(*s, width)).collect();
                let current = entries.iter().position(|s| *s == shown).unwrap_or(0);
                entries.reverse();
                (items, current, Chosen::Shell(entries))
            }
            None => {
                let mut rows = self.code_rows(entries);
                let active = self.screens.active_id();
                let items = rows.iter().map(|row| self.code_label(row, width, cx)).collect();
                let current = rows.iter().position(|row| matches!(row, CodeRow::Entry(_, Some(id)) | CodeRow::Screen(id) if *id == active)).unwrap_or(rows.len().saturating_sub(1));
                rows.reverse();
                (items, current, Chosen::Code(rows))
            }
        };
        if items.is_empty() {
            return;
        }
        let rows = (lines * 2 / 3).min(items.len()).min(lines.saturating_sub(6)).max(1);
        items.reverse();
        let selected = items.len() - 1 - current.min(items.len() - 1);
        // Delete закриває Shell чи Runs рядка — за тим самим знімком.
        let screens = match &chosen {
            Chosen::Shell(screens) => screens.clone(),
            Chosen::Code(_) => Vec::new(),
        };
        self.modals.show(
            crate::chooser::ChooserDialog::new("Screens", items, move |this, end, window, cx| this.screen_chosen(chosen, end, window, cx))
                .keys(crate::chooser::ChooserKeys::Screens)
                .on_key(move |this, key, index, _, cx| this.screen_list_key(&screens, key, index, cx))
                .selected(selected)
                .window(rows, cols)
                .boxed(),
        );
        cx.notify();
    }

    /// Delete у списку екранів (SH-11.1, SL-12.5): закрити Shell чи Runs
    /// рядка тим самим шляхом, що Ctrl+Shift+W; Run screen закриттям не
    /// закривається.
    fn screen_list_key(&mut self, screens: &[crate::runs::ShellScreen], key: &str, index: usize, cx: &mut Context<Self>) {
        let Some(item) = screens.get(index).copied().filter(|item| key == "delete" && self.shell_items().contains(item)) else { return };
        match item {
            crate::runs::ShellScreen::Shell(id) => {
                self.close_chooser(cx);
                self.close_shell(id, cx);
            }
            crate::runs::ShellScreen::Runs => {
                self.close_chooser(cx);
                self.close_runs_screen(cx);
            }
            crate::runs::ShellScreen::Run(_) => {}
        }
    }

    /// Вибір у списку екранів: рядок — за знімком, що й підписи (список
    /// обернений, згори — останній). Shell layer — екран, лише якщо він ще є
    /// (codeReview261008 #32); Code layer — екран
    /// пункту, а нема — новий екран пункту (EK-3.3).
    fn screen_chosen(&mut self, chosen: Chosen, end: crate::chooser::ChooserEnd, window: &mut Window, cx: &mut Context<Self>) {
        match (end, chosen) {
            (crate::chooser::ChooserEnd::Chosen(index), Chosen::Shell(screens)) => {
                if let Some(item) = screens.get(index).copied().filter(|item| self.shell_items().contains(item)) {
                    self.show_shell_screen(item);
                }
                self.focus_active(window, cx);
            }
            (crate::chooser::ChooserEnd::Chosen(index), Chosen::Code(rows)) => match rows.into_iter().nth(index) {
                Some(CodeRow::Entry(entry, screen)) => match screen.filter(|id| self.screens.contains(*id)).or_else(|| self.screen_of_entry(entry.entry)) {
                    Some(id) => self.show_screen(id, window, cx),
                    None => {
                        use mc_session::document::EntryHow;
                        let how = match entry.how {
                            EntryHow::Edit => crate::open::Open::Edit,
                            EntryHow::View => crate::open::Open::View,
                            EntryHow::Raw => crate::open::Open::Raw,
                        };
                        self.open_file(crate::open::OpenRequest::new(entry.place, how).entry(entry.entry), window, cx);
                    }
                },
                Some(CodeRow::Screen(id)) if self.screens.contains(id) => self.show_screen(id, window, cx),
                _ => {}
            },
            _ => {}
        }
    }

    /// Показати екран `id` Code layer.
    fn show_screen(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.screens.index_of(id) {
            self.switch_screen(index, window, cx);
        }
        self.focus_active(window, cx);
    }

    /// Підпис рядка Code layer: екран — свіжим станом екрана, пункт без
    /// екрана — тим, що каже список сесії.
    fn code_label(&self, row: &CodeRow, width: usize, cx: &Context<Self>) -> String {
        let screen = match row {
            CodeRow::Entry(_, Some(id)) | CodeRow::Screen(id) => self.screens.index_of(*id),
            CodeRow::Entry(_, None) => None,
        };
        if let Some(index) = screen {
            return self.screen_label(index, width, cx);
        }
        let CodeRow::Entry(entry, _) = row else { return String::new() };
        let place = mc_text::trim_left(&entry.place.title(), width.saturating_sub(4 + 6));
        match entry.how {
            mc_session::document::EntryHow::Edit => format!("Edit: {}{place}", if entry.dirty { "(*) " } else { "    " }),
            _ => format!("View:     {place}"),
        }
    }

    /// Вибір у «Choose codepage»: перший рядок — без перекодування.
    fn codepage_chosen(&mut self, index: usize, chosen: String, window: &mut Window, cx: &mut Context<Self>) {
        let codepage = index.checked_sub(1);
        let name = codepage.and_then(|i| mc_viewer::CODEPAGES.get(i)).map_or("", |(n, _)| *n);
        let charset = charset_named(name);
        if let Some(editor) = self.active_editor_mut() {
            if (charset.is_none() && !name.is_empty() && name != "UTF-8") || !editor.set_charset(charset, window, cx) {
                self.modals.error(format!("Cannot translate from {chosen}"));
            } else if let Some(doc) = self.active_document() {
                // Сторінкою пише Opsbox; текст уже змінили правки. З'єднання
                // нема — відмова одразу (DJ-3.6).
                match doc.mirror.set_charset(if name == "UTF-8" { "" } else { name }) {
                    Ok(set) => cx.spawn(async move |_, _| set.await).detach(),
                    Err(err) => {
                        self.modals.message("Codepage", err.to_string());
                    }
                }
            }
        } else if let Some(viewer) = self.active_text_viewer_mut()
            && !viewer.set_codepage(codepage)
        {
            self.modals.error(format!("Cannot translate from {chosen}"));
        }
    }

    /// Заголовок екрана в списку (`*_get_title`): `View:` і `Edit:` з позначкою
    /// змін, Diff — своїм заголовком.
    fn screen_label(&self, index: usize, width: usize, cx: &Context<Self>) -> String {
        let Some(screen) = self.screens.get(index) else { return String::new() };
        match screen {
            Screen::File(file) if file.mode() == crate::views::FileMode::Edit => {
                let modified = if file.modified(cx) { "(*) " } else { "    " };
                format!("Edit: {modified}{}", mc_text::trim_left(&file.path().title(), width.saturating_sub(4 + 6)))
            }
            Screen::File(file) => {
                let label = match file.view() {
                    Some(crate::views::FileView::Text(viewer)) => viewer.label(),
                    _ => file.shown_name(),
                };
                format!("View:     {}", mc_text::trim_left(&label, width.saturating_sub(4 + 6)))
            }
            other => Self::screen_title(other),
        }
    }

    /// Рядок стану кольором `status_bar`, а знак у колонці `modified_at` —
    /// кольором помилки теми: незбережене видно однаково в редакторі й у
    /// переглядачі буфера (bigjob doc-journal DJ-5.1, DJ-5.2).
    /// Рядків редактора в полі екрана файла під рядком стану. Рядок редактора
    /// GPUI округлює до цілих логічних пікселів (`line_height_in_pixels`), і
    /// при масштабі 1,3 він не дорівнює сітковому (27,3 проти 27
    /// пристроєвих) — рахуємо його власними, і лише цілі рядки, як у
    /// терміналі. Місце — в межах сітки екрана: нижче сітки ZMC не малює.
    /// Та сама висота — і розкладці, і редактору до першого показу
    /// (`McEditor::prepare`, SPEC instant-open FO-9.1).
    pub(crate) fn editor_rows(&self, window: &Window) -> usize {
        let editor_line = self.metrics.line_height.round();
        let grid = self.metrics.line_height * self.file_rows(window) as f32;
        (grid / editor_line).floor().max(0.) as usize
    }

    pub(crate) fn status_row(&self, line: String, modified_at: Option<usize>, columns: usize) -> AnyElement {
        let Some(at) = modified_at.filter(|at| *at < columns) else {
            return self.text(line, self.theme.status_bar, Some(columns));
        };
        let head = mc_text::cut_right(&line, at);
        let rest = line.strip_prefix(head.as_str()).unwrap_or_default();
        let mut chars = rest.chars();
        let mark = chars.next().map(String::from).unwrap_or_default();
        let tail = chars.as_str().to_string();
        div()
            .flex()
            .flex_row()
            .child(self.text(head, self.theme.status_bar, Some(at)))
            .child(self.text(mark, self.theme.error, Some(1)))
            .child(self.text(tail, self.theme.status_bar, Some(columns - at - 1)))
            .into_any_element()
    }

    pub(crate) fn screen_close(&mut self, _: &ScreenClose, window: &mut Window, cx: &mut Context<Self>) {
        // Shell layer (SL-12.5, SL-10.2): Ctrl+Shift+W закриває screen Shell
        // чи Runs; Run screen закриттям не закривається (зникає зі своїм Run).
        // Зі strip з командою — її screen Shell (ST-7.2).
        match self.session.shell.input_terminal() {
            Some(crate::runs::ShellScreen::Shell(id)) => {
                self.close_shell(id, cx);
                return;
            }
            Some(crate::runs::ShellScreen::Runs) => {
                self.close_runs_screen(cx);
                return;
            }
            _ => {}
        }
        // Спливне вікно редактора (підказка Alt+H, доповнення) закривається
        // першим, як Esc у Zed; екран — наступним натисканням (LC-5.2).
        if let Some(editor) = self.active_editor().or(self.active_source()).map(|state| state.editor.clone())
            && editor.update(cx, |editor, cx| editor.dismiss_menus_and_popups(true, window, cx))
        {
            cx.notify();
            return;
        }
        self.close_active(window, cx);
    }

    /// F10, Esc, View (F3) у перегляді: крок закриття активного екрана.
    /// Файл — у будь-якому режимі закривається цілком (DR-065).
    pub(crate) fn close_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.screens.active_id();
        match self.close_step(id, window, cx) {
            CloseStep::Ask(dialog) => {
                self.modals.show(dialog);
            }
            // Те саме правило «зайнятий», що й для виходу (EN-14.2).
            CloseStep::Busy => {
                self.modals.message("Close", BUSY_TEXT);
            }
            CloseStep::Closed | CloseStep::Pending => {}
        }
        cx.notify();
    }

    /// Крок закриття екрана `id` (EN-14.1): закрити, спитати (продовження
    /// належить екрану), чекати запису чи сказати, що зайнятий. Закритий
    /// екран веде далі своє продовження — сусідній файл чи вихід
    /// (`finish_close`).
    pub(crate) fn close_step(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) -> CloseStep {
        let Some(screen) = self.screen_by_id(id) else {
            return CloseStep::Closed;
        };
        match screen {
            Screen::Panels => CloseStep::Closed,
            Screen::Diff(state) if state.busy => CloseStep::Busy,
            // `dview_ok_to_exit`: злиті файли — запитання «Quit»; «Esc is No»
            // — файли повертаються з копій.
            Screen::Diff(state) if state.is_merged() => CloseStep::Ask(
                // Знято зміною сесії — виходу не вести (SPEC transitions TS-2.2).
                crate::query::QueryDialog::ended("Quit", crate::modal::DIFF_QUIT.into(), &crate::modal::QUERY_YES_NO, 0, false, move |this, answer, end, window, cx| {
                    if end != crate::dialog::DialogEnd::Dismissed {
                        this.answer_diff_quit(id, answer.unwrap_or(1), window, cx)
                    }
                })
                .boxed(),
            ),
            Screen::Diff(_) => {
                self.finish_buffer_diff(id, cx);
                self.finish_close(id, window, cx);
                CloseStep::Closed
            }
            // Закриття вже йде: запис після «Save before close?» Yes.
            Screen::File(file) if matches!(file.after_save, Some(crate::views::AfterSave::Close)) => CloseStep::Pending,
            // «Close file» (`edit_ok_to_quit`, `editcmd.c:1508`): `query_set_sel
            // (2)` — фокус на Cancel; Esc — Cancel.
            Screen::File(file) if file.closing_loses(cx) => {
                let prompt = format!("File {} was modified.\nSave before close?", file.path().title());
                CloseStep::Ask(
                    crate::query::QueryDialog::new("Close file", prompt, &crate::modal::QUERY_YES_NO_CANCEL, 2, false, move |this, answer, window, cx| {
                        this.answer_close_file(id, answer.unwrap_or(2), window, cx)
                    })
                    .boxed(),
                )
            }
            Screen::File(_) => {
                self.finish_close(id, window, cx);
                CloseStep::Closed
            }
        }
    }

    /// Відповідь на «Quit» переглядача різниць `id`: 0 — зберегти, 1 —
    /// повернути файли з копій. Обидві закривають переглядач; Esc — те саме,
    /// що No. Під час виходу — далі наступний екран, що питає.
    pub(crate) fn answer_diff_quit(&mut self, id: u64, answer: usize, window: &mut Window, cx: &mut Context<Self>) {
        if answer == 0 {
            self.diff_save(id, cx);
        } else if let Some(state) = self.diff_by_id_mut(id) {
            let restores = state.discard();
            self.diff_restore(restores, cx);
        }
        self.finish_buffer_diff(id, cx);
        self.finish_close(id, window, cx);
    }

    /// `dview_save` активного переглядача: копії злиттів геть. Злите вже на
    /// місці, і на сервері теж: половини — справжні файли (SPEC §45.6).
    pub(crate) fn diff_save(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(state) = self.diff_by_id_mut(id) else {
            return;
        };
        let (_, backups) = state.save();
        // Копії злиттів прибирає Opsbox; не прибралась — у журнал.
        let link = self.link_target();
        for backup in backups {
            let call = crate::call::Call::service().context(format!("Cannot remove the merge backup {}", backup.display()));
            self.call(link.clone(), call, move |host| host.files().remove(&backup), |_, (), _| {}, cx);
        }
    }

    /// Робить активним екран `index`.
    pub(crate) fn switch_screen(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.screens.activate_at(index);
        self.focus_active(window, cx);
    }

    /// Видимий екран змінився (I-20.5a, R-26): подія переходу стану, а не
    /// шляху перемикання. Видимий екран визначають разом стек екранів Code
    /// layer і показ Shell layer, тож зміна ловиться в кожному кадрі —
    /// з будь-якого шляху (Ctrl+[, список, Ctrl+O, повернення з Run screen).
    pub(crate) fn visible_changed(&mut self, cx: &mut Context<Self>) {
        let visible = (self.session.shell.shown(), self.screens.active_id());
        if self.visible == Some(visible) {
            return;
        }
        self.visible = Some(visible);
        if visible.0.is_none() {
            self.diff_check_stale(cx);
        }
    }

    /// Переглядач різниць став видимим: чиї файли змінились, поки його не
    /// було видно (редактор зберіг, команда в Shell), перечитується — злиття
    /// рахувалося б від старого змісту.
    fn diff_check_stale(&mut self, cx: &mut Context<Self>) {
        if let Screen::Diff(state) = self.screen()
            && !state.busy
            && self.quiet().is_some()
        {
            // Чи файли ще ті самі, питаємо Opsbox; змінені — перечитати.
            let (paths, seen) = (state.paths.clone(), state.seen());
            // Перечитується той самий переглядач, і лише поки він згори:
            // звіряється номер екрана.
            let id = self.screens.active_id();
            cx.spawn(async move |this, cx| {
                if crate::diff_view::DiffState::is_stale(seen).await {
                    this.update(cx, |this, cx| {
                        if this.screens.active_id() == id
                            && this.diff_by_id(id).is_some_and(|state| state.paths == paths && !state.busy)
                        {
                            this.diff_refresh(id, None, false, cx);
                        }
                    })
                    .ok();
                }
            })
            .detach();
        }
    }

    /// Вихід без збереження: файли повертаються з копій злиттів — вміст копії
    /// на місце файла (той самий inode: жорсткі лінки лишаються).
    pub(crate) fn diff_restore(&mut self, restores: Vec<(mc_vfs::VfsPath, mc_vfs::VfsPath)>, cx: &mut Context<Self>) {
        for (file, backup) in restores {
            let path = crate::views::name_of(&file);
            // Вузол копії, читання на ньому і, після успішного запису,
            // `remove` на тому самому вузлі: прибирається саме та копія, яку
            // прочитано (bigjob opsbox-protocol PT-6.17).
            let work = move |host: mc_session::Session| async move {
                let mc_session::Found { object: copy, reply } = host.files().node(&backup, true);
                let (_, bytes) = futures::join!(reply, copy.read_all());
                host.files().write_all(&file, &bytes.ok()?).await.ok()?;
                let _ = copy.remove().await;
                Some(())
            };
            // Повернення з копії міняє час зміни файла: наступне F2
            // редактора не про чужі зміни (codeReview260929 WGF #83).
            self.call_result(crate::targets::Target::Window, crate::call::Call::action(), work, move |this, restored, _| {
                if restored.is_none() {
                    return;
                }
                for screen in this.screens.iter_mut() {
                    if let Screen::File(screen) = screen
                        && let Some(editor) = screen.editor_mut().filter(|editor| editor.path == path)
                    {
                        editor.skip_mtime_check = true;
                    }
                }
            }, cx);
        }
    }

    /// Відповідь на «Close file»: 0 — зберегти й закрити, 1 — закрити без
    /// збереження, 2 — лишитися в редакторі.
    pub(crate) fn answer_close_file(&mut self, screen: u64, answer: usize, window: &mut Window, cx: &mut Context<Self>) {
        // Екрана вже нема (скидання сесії зняло й питання): відповідати
        // нікому, а вихід, що чекав на нього, іде далі — не висить.
        if self.file_by_id(screen).is_none() {
            if self.quit.is_some() {
                self.quit_answered(None, window, cx);
            }
            return;
        }
        let closed = match answer {
            0 => {
                // Файл без імені — «Save As»; закриття — наступним F10.
                if self.file_by_id(screen).is_some_and(|f| f.editor().is_some() && f.path().is_unnamed()) {
                    self.stay_open(screen);
                    self.editor_save_as(&EditorSaveAs, window, cx);
                    return;
                }
                // Закриття — коли Opsbox запише (і після питань запису):
                // продовження несе екран.
                if let Some(file) = self.file_by_id_mut(screen)
                    && file.after_save.is_none()
                {
                    file.after_save = Some(crate::views::AfterSave::Close);
                }
                self.save_file(window, cx);
                cx.notify();
                return;
            }
            // Без збереження: і чернетку геть — від змін відмовились.
            1 => {
                let pos = self.screen_position(screen, window, cx);
                if let Some(close) = self.file_by_id_mut(screen).and_then(|file| file.close_entry(true, pos)) {
                    cx.spawn(async move |_, _| close.await).detach();
                }
                true
            }
            _ => false,
        };
        if closed {
            self.finish_close(screen, window, cx);
            return;
        }
        // Cancel — лишитися; сусідній файл (FileNext) не відкривається,
        // вихід скасовано.
        self.stay_open(screen);
        cx.notify();
    }

    /// Закрити екран `id` (запис скінчився чи не потрібен, злиття вирішено),
    /// активний він чи ні (OP-4.4): позиція, закриття, і далі — його
    /// продовження: сусідній файл (FileNext) чи наступний крок виходу.
    pub(crate) fn finish_close(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let next = match self.file_by_id_mut(id).and_then(|file| file.after_save.take()) {
            Some(crate::views::AfterSave::View(next)) => Some(next),
            _ => None,
        };
        // Позиція — у закриття пункту (PT-5.11).
        let pos = self.screen_position(id, window, cx);
        if let Some(close) = self.file_by_id_mut(id).and_then(|file| file.close_entry(false, pos)) {
            cx.spawn(async move |_, _| close.await).detach();
        }
        self.close_screen_id(id, cx);
        self.focus_active(window, cx);
        if self.quit.is_some() {
            self.quit_screen_closed(id, window, cx);
            cx.notify();
            return;
        }
        self.after_close_file(next, window, cx);
        cx.notify();
    }

    /// Екран `id` лишається відкритим: людина чи запис скасували закриття
    /// (OP-4.4). Його продовження (`after_save`) — і сусідній файл, і крок
    /// виходу — закінчується тут, а вихід скасовано.
    pub(crate) fn stay_open(&mut self, id: u64) {
        if let Some(file) = self.file_by_id_mut(id) {
            file.after_save = None;
        }
        self.quit = None;
    }

    /// Екран файла за номером.
    pub(crate) fn file_by_id_mut(&mut self, id: u64) -> Option<&mut crate::views::FileScreen> {
        match self.screen_by_id_mut(id) {
            Some(Screen::File(file)) => Some(file),
            _ => None,
        }
    }

    pub(crate) fn file_by_id(&self, id: u64) -> Option<&crate::views::FileScreen> {
        match self.screen_by_id(id) {
            Some(Screen::File(file)) => Some(file),
            _ => None,
        }
    }

    pub(crate) fn view(&mut self, _: &View, _w: &mut Window, cx: &mut Context<Self>) {
        // View (F3) над файлом: у редагуванні — перегляд того самого файла,
        // у перегляді — закрити файл (DR-065).
        if let Some(file) = self.file() {
            if file.mode() == crate::views::FileMode::Edit {
                let request = crate::open::OpenRequest::view(file.path().clone()).screen(self.screens.active_id());
                self.open_file(request, _w, cx);
            } else {
                self.close_active(_w, cx);
            }
            return;
        }
        if let Some(path) = self.find_results_file() {
            // Результати лишаються на стеку, поки екран файла не відкрито:
            // новий екран відкладає їх сам (`push_screen`), а вже відкритий —
            // тут.
            self.open_file(crate::open::OpenRequest::view(path), _w, cx);
            self.shelve_find_results();
            return;
        }
        let Some(entry) = self.list(self.active).selected().cloned() else {
            return;
        };
        if entry.is_dir() {
            return;
        }
        // Найкращий показ (SPEC I-18.10) — і для файла з архіву чи сервера:
        // екран — на самому місці (SPEC §45.6).
        self.open_file(crate::open::OpenRequest::view(entry.path()), _w, cx);
    }

    pub(crate) fn hex_mode(&mut self, _: &HexMode, window: &mut Window, cx: &mut Context<Self>) {
        // Вигляд вікна файла — у `mc_viewer` з того самого зміщення (FO-4.8).
        if self.window_to_viewer(true, window, cx) {
            return;
        }
        if let Some(viewer) = self.active_text_viewer_mut() {
            viewer.toggle_mode();
            cx.notify();
        }
        self.viewer_back_to_window(window, cx);
    }

    /// F9 — Format/Unform (`mcview_toggle_nroff_mode`).
    pub(crate) fn nroff_mode(&mut self, _: &NroffMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.window_to_viewer(false, window, cx) {
            return;
        }
        if let Some(viewer) = self.active_text_viewer_mut() {
            viewer.toggle_nroff();
            cx.notify();
        }
        self.viewer_back_to_window(window, cx);
    }

    pub(crate) fn wrap_mode(&mut self, _: &WrapMode, _w: &mut Window, cx: &mut Context<Self>) {
        if self.source_wrap(cx) {
            return;
        }
        if let Some(viewer) = self.active_text_viewer_mut() {
            viewer.toggle_wrap();
            cx.notify();
        }
    }

    pub(crate) fn goto(&mut self, _: &Goto, _w: &mut Window, cx: &mut Context<Self>) {
        match self.file().and_then(|file| file.body()).map_or(crate::views::GotoBy::None, |body| body.goto_by()) {
            crate::views::GotoBy::Line => self.editor_goto(&EditorGoto, _w, cx),
            crate::views::GotoBy::Viewer => {
                self.show_dialog(crate::field_dialogs::GotoDialog {
                    input: self.history_input("", 20, "mc.view.goto").last_text(),
                });
                cx.notify();
            }
            crate::views::GotoBy::None => {}
        }
    }

    pub(crate) fn viewer_scroll(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.viewer_step(move |viewer| viewer.scroll(delta), cx);
    }

    pub(crate) fn render_viewer(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let columns = self.metrics.columns_in(window.viewport_size().width);
        // Рядок стану згори, решта — текст: рядка F-клавіш немає (PRD V-2.2).
        let rows = self.file_rows(window);
        let (title, mode, lines, status) = {
            let Some(viewer) = self.active_text_viewer_mut() else {
                return div().into_any_element();
            };
            viewer.set_window(rows, columns);
            let lines = viewer.marked_lines();
            // Сторінок, яких показ не знайшов, і наступних — просимо.
            self.viewer_fetch(cx);
            let viewer = self.active_text_viewer_mut().expect("переглядач щойно був");
            (
                viewer.label(),
                viewer.mode,
                lines,
                (viewer.dpy_end, viewer.size, viewer.percent(), viewer.top),
            )
        };
        let (dpy_end, size, percent, top) = status;

        // Рядок стану — `mcview_display_status` (`display.c:146`): шлях
        // (обрізаний посередині) на `cols - 34`, з колонки `cols - 32` —
        // кінець показаного й розмір (`%9d/%s`), праворуч — відсоток.
        let mut line: Vec<char> = vec![' '; columns];
        let put = |line: &mut Vec<char>, at: usize, text: &str| {
            for (offset, ch) in text.chars().enumerate() {
                if let Some(slot) = line.get_mut(at + offset) {
                    *slot = ch;
                }
            }
        };
        if columns > 40 {
            let position = if mode == mc_viewer::Mode::Hex {
                format!("0x{top:08x}")
            } else {
                format!("{dpy_end:>9}/{} ", mc_panel::size_trunc(size, 5))
            };
            put(&mut line, columns - 32, &position);
            put(&mut line, 0, &mc_text::truncate_middle(&title, columns - 34));
        } else {
            put(&mut line, 0, &mc_text::truncate_middle(&title, columns.saturating_sub(5)));
        }
        if columns > 26 {
            put(&mut line, columns - 4, &format!("{percent:>3}%"));
        }
        let status: String = line.into_iter().collect();

        // Знайдене — `viewselected` скіна MC (`yellow;cyan`); жирний і
        // підкреслений режиму Format — `viewbold`, `viewunderline`.
        let selected = crate::editsearch::found_style(&self.theme);
        let style_of = |attr: mc_viewer::Attr| match attr {
            mc_viewer::Attr::Normal => self.theme.panel,
            mc_viewer::Attr::Bold => self.theme.viewer_bold,
            mc_viewer::Attr::Underline => self.theme.viewer_underline,
            mc_viewer::Attr::BoldUnderline => self.theme.viewer_bold_underline,
        };
        let mut body = div().flex().flex_col().flex_1();
        for line in lines {
            if line.found.is_none() && line.attrs.is_empty() && line.colors.is_empty() {
                body = body.child(self.text(line.text, self.theme.panel, None));
                continue;
            }
            // Шматки однакового вигляду підряд.
            let mut row = div().flex();
            let mut run = String::new();
            let mut run_style = None;
            for (i, c) in line.text.chars().enumerate() {
                let attr = line.attrs.get(i).copied().unwrap_or(mc_viewer::Attr::Normal);
                let style = if line.found.as_ref().is_some_and(|f| f.contains(&i)) {
                    selected
                } else if let Some(color) = line.colors.get(i).copied().flatten() {
                    // Підсвітка синтаксису (B-021) чи колір SGR (SH-9.8) — колір
                    // знака на тлі панелі; без прозорості — колір теми `N`.
                    let fg = if color & 0xff == 0 { self.theme.palette.indexed((color >> 8 & 0xff) as u16) } else { gpui::rgba(color).into() };
                    mc_theme::Style::new(fg, self.theme.panel.bg)
                } else {
                    style_of(attr)
                };
                if run_style.is_some_and(|s| s != style) {
                    row = row.child(self.text(std::mem::take(&mut run), run_style.unwrap_or(style), None));
                }
                run_style = Some(style);
                run.push(c);
            }
            if let Some(style) = run_style {
                row = row.child(self.text(run, style, None));
            }
            body = body.child(row);
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(self.theme.panel.bg)
            .child(self.text(status, self.theme.status_bar, Some(columns)))
            .child(body)
            .into_any_element()
    }

    /// «Syntax highlighting...» (`edit_syntax_dialog`, `syntax.c:1457`):
    /// список-вікно «Choose syntax highlighting» — `< Auto >`, `< Reload
    /// Current Syntax >` і мови, курсор на поточній.
    pub(crate) fn editor_syntax_choose(&mut self, _: &EditorSyntaxChoose, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor() else {
            return;
        };
        let current = editor.language_name(cx);
        let mut items = vec!["< Auto >".to_string(), "< Reload Current Syntax >".to_string()];
        let names = mc_editor::language_names(cx);
        let selected = current
            .and_then(|current| names.iter().position(|n| *n == current))
            .map_or(0, |i| i + SYNTAX_DEFAULT_ENTRIES);
        items.extend(names);
        let lines = self.screen_rows(window);
        let columns = self.window_columns(window);
        // `listbox_window_new (LIST_LINES, MAX_ENTRY_LEN, …)`.
        let rows = SYNTAX_LIST_LINES.min(items.len()).min(lines.saturating_sub(6)).max(1);
        let cols = (SYNTAX_ENTRY_LEN + 2).min(columns.saturating_sub(6));
        let names = items.clone();
        self.modals.show(
            crate::chooser::ChooserDialog::new(SYNTAX_TITLE, items, move |this, end, _, cx| {
                if let crate::chooser::ChooserEnd::Chosen(index) = end
                    && let Some(chosen) = names.get(index).cloned()
                {
                    this.syntax_chosen(index, chosen, cx);
                }
            })
            .keys(crate::chooser::ChooserKeys::Syntax)
            .selected(selected)
            .window(rows, cols)
            .boxed(),
        );
        cx.notify();
    }

    /// Вибір у «Choose syntax highlighting»: `< Auto >` — мова за файлом,
    /// `< Reload Current Syntax >` — та сама наново, решта — названа.
    pub(crate) fn syntax_chosen(&mut self, selected: usize, name: String, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor() else {
            return;
        };
        let name = match selected {
            0 => None,
            1 => editor.language_name(cx),
            _ => Some(name),
        };
        editor.set_syntax(name, cx).detach();
    }

    /// `select_charset` (`selcodepage.c`): список-вікно «Choose codepage» —
    /// `-  < No translation >` і сторінки з гарячими клавішами `0`–`9`, `a`–.
    /// У редакторі — кодування файла (`edit_select_codepage_cmd`).
    pub(crate) fn select_codepage(&mut self, _: &SelectCodepage, window: &mut Window, cx: &mut Context<Self>) {
        let current = if let Some(editor) = self.active_editor() {
            let name = editor.charset_name();
            mc_viewer::CODEPAGES.iter().position(|(n, _)| *n == name).map_or(0, |i| i + 1)
        } else if let Some(viewer) = self.active_text_viewer() {
            viewer.codepage.map_or(0, |i| i + 1)
        } else {
            return;
        };
        let mut items = vec!["-  < No translation >".to_string()];
        items.extend(
            mc_viewer::CODEPAGES
                .iter()
                .enumerate()
                .map(|(i, (_, name))| format!("{}  {name}", codepage_hotkey(i))),
        );
        let lines = self.screen_rows(window);
        let columns = self.window_columns(window);
        // `ENTRY_LEN + 2`; рядків — сторінки й `< No translation >`.
        let rows = items.len().min(lines.saturating_sub(6)).max(1);
        let cols = 32usize.max("Choose codepage".len() + 4).min(columns.saturating_sub(6));
        let names = items.clone();
        self.modals.show(
            crate::chooser::ChooserDialog::new("Choose codepage", items, move |this, end, window, cx| {
                if let crate::chooser::ChooserEnd::Chosen(index) = end {
                    this.codepage_chosen(index, names.get(index).cloned().unwrap_or_default(), window, cx);
                }
            })
            .keys(crate::chooser::ChooserKeys::Codepage)
            .selected(current)
            .window(rows, cols)
            .boxed(),
        );
        cx.notify();
    }

    /// F4: вбудований редактор (§19). Якщо користувач вимкнув внутрішній
    /// редактор, запускається зовнішній у терміналі (F-6.27).
    pub(crate) fn edit(&mut self, _: &Edit, window: &mut Window, cx: &mut Context<Self>) {
        // Edit (F4) над файлом у перегляді — редагування того самого файла
        // на тому самому екрані.
        if let Some(path) = self.view_path() {
            let request = crate::open::OpenRequest::edit(path).screen(self.screens.active_id());
            self.open_file(request, window, cx);
            return;
        }
        if let Some(path) = self.find_results_file() {
            // Результати відкладає новий екран (`push_screen`); файл, уже
            // відкритий на екрані, — тут: екран, що був і до запиту. Поріг —
            // той самий, що для F4 з панелі (codeReview261006 #11); архів
            // відкривається «лише читання».
            let before: Vec<u64> = self.screens.with_ids().map(|(id, _)| id).collect();
            let request = crate::open::OpenRequest::edit(path).then(move |this, id, _, _| {
                if before.contains(&id) {
                    this.shelve_find_results();
                }
            });
            self.open_file(request, window, cx);
            return;
        }
        let Some(entry) = self.list(self.active).selected() else {
            return;
        };
        if entry.is_dir() {
            return;
        }
        if entry.position.is_some() {
            let entry = entry.clone();
            self.edit_at_position(&entry, window, cx);
            return;
        }
        // Файл на сервері чи в архіві — документ на самому місці; що туди
        // можна писати, знає документ (SPEC §45.4).
        if entry.local_path().is_none() {
            self.open_file(crate::open::OpenRequest::edit(entry.path()), window, cx);
            return;
        }
        self.edit_local(entry.path(), window, cx);
    }

    /// Enter і F4 на записі з позицією (CX-5.1): редактор на рядку й
    /// колонці з виводу `grep -n` чи компілятора.
    pub(crate) fn edit_at_position(&mut self, entry: &mc_panel::FileEntry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(position) = entry.position.clone() else {
            return;
        };
        let request = crate::open::OpenRequest::edit(entry.path()).at(crate::open::At::Caret(position.text_pos()));
        self.open_file(request, window, cx);
    }

    /// F4 на файлі на диску (`edit_cmd`): спершу дія Edit за типом; тип
    /// файла, якого ще нема, — `file` у фоні, і тоді ще раз.
    fn edit_local(&mut self, path: mc_vfs::VfsPath, window: &mut Window, cx: &mut Context<Self>) {
        let retry_path = path.clone();
        let Some(found) = self.ext_action(&path, mc_ext::Action::Edit, window, cx, move |this, window, cx| {
            this.edit_local(retry_path, window, cx)
        }) else {
            return;
        };
        // `%f` — повний шлях, як `vfs_path_get_last_path_str` у `exec_get_file_name`.
        match found {
            Some(value) => self.run_ext_value(&path, &path.display(), value, window, cx),
            None => self.open_file(crate::open::OpenRequest::edit(path), window, cx),
        }
    }

    pub(crate) fn render_editor(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(state) = self.active_editor() else {
            return div().into_any_element();
        };
        let columns = self.metrics.columns_in(window.viewport_size().width);
        // `edit_status_fullscreen` (`editdraw.c:198`): ім'я файлу (повний шлях
        // лише з `state_full_filename`) не коротше 16 знакомісць, три
        // пробіли, рядок стану; задовге ім'я ріжеться посередині.
        let mut full = state.status(window, cx);
        // Перший етап F4 (SPEC instant-open FO-7.1, FO-4.4): числа — файла,
        // а не вікна; буфер вікна правиться лише кодом.
        if let Some(win) = self.file().and_then(|file| file.window.as_deref()) {
            full.modified = false;
            let base = win.base.unwrap_or(0) as u32;
            full.offset = win.file_of_buffer(full.offset, cx) as usize;
            full.size = win.size as usize;
            full.lines = win.lines.map_or(full.lines + base, |lines| lines as u32);
            full.line += base;
            full.top_line += base;
        }
        // Місце не дає запису (архів, файл без прав): видно одразу, а F2
        // веде в Save As (SPEC §45.4). Позначка — частина рядка стану: ім'я
        // файла ріжеться, щоб вона влізла, а правий край займають кнопки.
        let read_only = self.file().and_then(|file| file.doc()).is_some_and(|doc| !doc.writable);
        let status = if read_only { format!("[read-only] {}", full.text()) } else { full.text() };
        let status_len = mc_text::display_width(&status);
        let name = if self.conf.config().editor.state_full_filename {
            state.path.to_string_lossy().into_owned()
        } else {
            state
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let mut name_len = mc_text::display_width(&name).max(16);
        let name = if name_len + 3 + status_len + 5 >= columns {
            name_len = if 16 + 3 + status_len + 5 >= columns {
                16
            } else {
                columns - (3 + status_len + 5)
            };
            mc_text::truncate_middle(&name, name_len)
        } else {
            name
        };
        let line = format!("{}{status}", pad_right(&name, name_len + 3));
        // Незбережене — «M» кольором помилки (DJ-5.1); решта рядка — як у MC.
        let modified_at = full.modified.then(|| name_len + 3 + if read_only { "[read-only] ".len() } else { 0 } + full.modified_column());

        // lscode (SPEC lscode LC-4.4): індексація проєкту файла йде чи впала.
        let line = match self.lsp_progress() {
            Some(progress) => format!("{line}  [{progress}]"),
            None => line,
        };
        let mut line = pad_right(&mc_text::truncate_right(&line, columns), columns);
        // `edit_draw_window_icons`: `[*][X]` в останніх шести колонках.
        if columns > 6 {
            line = format!("{}[*][X]", pad_right(&mc_text::cut_right(&line, columns - 6), columns - 6));
        }
        // Лише цілі рядки редактора (`editor_rows`).
        let editor_line = self.metrics.line_height.round();
        let rows = self.editor_rows(window);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(self.theme.panel.bg)
            // Рядок стану — на всю ширину вікна: текст у цілих колонках, а
            // дробовий залишок праворуч — того ж кольору.
            .child(
                div()
                    .w_full()
                    .bg(self.theme.status_bar.bg)
                    .child(self.status_row(line, modified_at, columns)),
            )
            .child(
                div()
                    .relative()
                    .h(editor_line * rows as f32)
                    .overflow_hidden()
                    // Миша: клік — порожнє виділення (виділення нема);
                    // протягнуте Zed стає нашим, а по відпусканню лишається
                    // курсор (SPEC I-19.8). Фаза захоплення: Zed
                    // зупиняє подію в себе.
                    .capture_any_mouse_down(cx.listener(|this, event: &gpui::MouseDownEvent, _, _| {
                        if event.button == gpui::MouseButton::Left
                            && let Some(state) = this.active_editor_mut()
                        {
                            state.mouse_down();
                        }
                    }))
                    .capture_any_mouse_up(cx.listener(|_, event: &gpui::MouseUpEvent, window, cx| {
                        if event.button == gpui::MouseButton::Left {
                            cx.defer_in(window, |this, window, cx| {
                                if let Some(state) = this.active_editor_mut() {
                                    state.mouse_up(window, cx);
                                }
                                this.editor_observed(cx);
                            });
                        }
                    }))
                    .child(state.editor.clone())
                    .when(self.conf.config().editor.wrap, |el| {
                        el.child(self.wrap_hooks(state, rows, editor_line, columns, window, cx))
                    }),
            )
            .into_any_element()
    }

    /// Гачки переносу поверх редактора (DR-051): ↩ в останній колонці
    /// розірваного рядка, ↪ у другій колонці продовження. Тонкі лінії
    /// тьмяним кольором тексту — не знаки: у текст і виділення не входять.
    pub(crate) fn wrap_hooks(
        &self,
        state: &mc_editor::McEditor,
        rows: usize,
        line: Pixels,
        columns: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let marks = state.wrap_marks(rows, window, cx);
        let metrics = self.metrics.clone();
        let mut color = self.theme.panel.fg;
        color.a = 0.5;
        gpui::canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let cell = metrics.cell_width;
                let t = metrics.line_thickness;
                for (i, mark) in marks.marks.iter().enumerate() {
                    let top = bounds.origin.y + line * (i as f32 - marks.offset);
                    if mark.broken {
                        let x = bounds.origin.x + cell * columns.saturating_sub(1) as f32;
                        paint_hook(window, &metrics, x, top, cell, line, t, false, color);
                    }
                    if mark.continuation {
                        let x = bounds.origin.x + cell;
                        paint_hook(window, &metrics, x, top, cell, line, t, true, color);
                    }
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }

    /// F-10.15: два позначені файли активної панелі; інакше — як
    /// `dview_diff_cmd` (`ydiff.c:3416`): поточний файл лівої панелі проти
    /// поточного файлу правої, каталог — помилка (DR-031).
    /// `dview_diff_cmd`: current-файл лівої панелі проти current-файлу правої.
    fn compare_targets(&self) -> Result<[mc_vfs::VfsPath; 2], String> {
        let current = |side: Side| {
            let entry = self
                .list(side)
                .selected()
                .ok_or_else(|| "File name is empty!".to_string())?;
            if entry.is_dir() {
                return Err(format!("{}\nis a directory", entry.name.to_string_lossy()));
            }
            Ok(entry.path())
        };
        Ok([current(Side::Left)?, current(Side::Right)?])
    }

    pub(crate) fn compare_files(&mut self, _: &CompareFiles, _w: &mut Window, cx: &mut Context<Self>) {
        let targets = match self.compare_targets() {
            Ok(targets) => targets,
            Err(body) => {
                self.modals.error(body);
                cx.notify();
                return;
            }
        };
        // Поріг «File is too large» (FL-6.2): обидва боки читаються в
        // пам'ять Pult цілком, тож великий файл — спершу питання.
        let probe = targets.clone();
        self.call_result(self.link_target(), crate::call::Call::action().wait(),
            move |host| async move {
                let mut sizes = [0; 2];
                for (size, path) in sizes.iter_mut().zip(&probe) {
                    *size = host.files().metadata(path, true).await.map_or(0, |meta| meta.size);
                }
                sizes
            },
            move |this, sizes, cx| {
                let threshold = this.edit_threshold();
                let Some(large) = sizes.iter().position(|size| *size > threshold) else {
                    this.compare_paths(targets, cx);
                    return;
                };
                let text = format!("File \"{}\" is too large.\nOpen it anyway?", targets[large].display());
                this.modals.show(crate::query::QueryDialog::new("Warning", text, &["&Yes", "&No"], 0, false, move |this, answer, _, cx| {
                    if answer == Some(0) {
                        this.compare_paths(targets, cx);
                    }
                }).boxed());
                cx.notify();
            },
            cx,
        );
    }

    /// Порівняння двох файлів у переглядачі різниць.
    fn compare_paths(&mut self, targets: [mc_vfs::VfsPath; 2], cx: &mut Context<Self>) {
        let [left, right] = targets;
        // Читання й порівняння — у фоні: великі чи дуже різні файли
        // рахуються секундами, вікно на цей час не завмирає.
        // Половини — справжні місця: файл сервера чи архіву читає Opsbox з
        // самого місця (SPEC §45.6).
        let background = cx.background_executor().clone();
        let work = move |host: mc_session::Session| async move {
            let paths = [left, right];
            let read = crate::diff_view::DiffState::read(host.clone(), paths.clone(), [None, None], background).await?;
            let state = crate::diff_view::DiffState::new(paths, read);
            Ok::<_, String>(state)
        };
        // Переглядач різниць відкривається над екраном, з якого його
        // просили; екран тим часом закрито — порівняння вже не потрібне.
        self.call(self.screen_target(), crate::call::Call::action(), work, |this, state, _| {
            this.push_screen(Screen::Diff(Box::new(state)));
        }, cx);
    }

    /// `edit_save_file`: запис файла поточного редактора — його пише Opsbox
    /// з основної копії (P-6.3). Що робити після запису (закрити, сусідній
    /// файл), несе сам екран (`after_save`, OP-4.3); питання, які ставить
    /// запис, продовжують його самі.
    pub(crate) fn save_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_file_checked(false, window, cx);
    }

    /// `save_file`; `newline_ok` — людина вже відповіла Continue на
    /// попередження про перевід рядка. Запис один — на місці (SPEC §45.2):
    /// режимів і питання про жорсткі лінки нема. Місце, що не дає запису, —
    /// одразу Save As з тим самим ім'ям (SPEC §45.4).
    /// «Check POSIX new line» (`edit_check_newline`, `editcmd.c:363`): файл
    /// без переводу рядка в кінці — питання; Continue — `then` з перевіркою
    /// пройденою, Cancel — екран лишається. `true` — питання поставлено.
    /// Спільне для F2 і Save As (`editcmd.c:967`, R-27).
    pub(crate) fn ask_newline(&mut self, then: fn(&mut Self, bool, &mut Window, &mut Context<Self>), cx: &mut Context<Self>) -> bool {
        if !self.conf.config().editor.check_posix_newline {
            return false;
        }
        let text = self.file().and_then(|file| file.editor()).map(|state| state.text(cx)).unwrap_or_default();
        if text.is_empty() || text.ends_with('\n') {
            return false;
        }
        let screen = self.screens.active_id();
        self.modals.show(crate::query::QueryDialog::new("Warning", "The file you are saving does not end with a newline.".into(), &["C&ontinue", "&Cancel"], 0, true, move |this, answer, window, cx| {
            if answer == Some(0) && this.screens.active_id() == screen { then(this, true, window, cx); } else { this.stay_open(screen); }
        }).boxed());
        cx.notify();
        true
    }

    pub(crate) fn save_file_checked(&mut self, newline_ok: bool, window: &mut Window, cx: &mut Context<Self>) {
        let screen = self.screens.active_id();
        if self.file().and_then(|file| file.doc()).is_some_and(|doc| !doc.writable) {
            self.save_elsewhere(window, cx);
            return;
        }
        if !newline_ok && self.ask_newline(Self::save_file_checked, cx) {
            return;
        }
        let Some(file) = self.file() else {
            return;
        };
        let (Some(state), Some(doc)) = (file.editor(), file.doc()) else {
            // Запису не буде: продовження не чекає його марно.
            self.stay_open(screen);
            return;
        };
        // Файл змінив хтось інший, відколи його прочитано, — «Save anyway?».
        let options = mc_session::document::SaveOptions { check_modified: !state.skip_mtime_check };
        // Збережено буде рівно те, що є зараз: правки йдуть тим самим
        // об'єктом документа раніше за запис.
        let version = state.version(cx);
        let save = doc.mirror.save(&options);
        if let Some(file) = self.file_mut() {
            file.saving = Some(version.clone());
        }
        cx.spawn_in(window, async move |this, cx| {
            let saved = save.await;
            this.update_in(cx, |this, window, cx| this.file_saved(screen, saved, version, window, cx)).ok();
        })
        .detach();
    }

    /// Записати не вдалось чи місце запису не дає: Save As з тим самим
    /// ім'ям. Буфер і чернетка цілі, правки не губляться (SPEC §45.4);
    /// закриття й вихід, що чекали запису, скасовано.
    fn save_elsewhere(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stay_open(self.screens.active_id());
        self.editor_save_as(&EditorSaveAs, window, cx);
    }

    /// Відповідь Opsbox на запис екрана `screen` (OP-4.4): екран береться за
    /// номером, і його продовження (`after_save`) завершується в усіх
    /// гілках, активний він чи ні.
    fn file_saved(
        &mut self,
        screen: u64,
        saved: Result<mc_session::document::Saved, mc_vfs::VfsError>,
        version: clock::Global,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use mc_session::document::Saved;
        let is_active = self.screens.active_id() == screen;
        let Some(file) = self.file_by_id_mut(screen) else {
            return;
        };
        file.saving = None;
        let closing = file.after_save.is_some();
        match saved {
            Ok(Saved::Saved(_) | Saved::Joined(_)) => {
                for editor in file.zed_editors_mut() {
                    editor.mark_saved_at(version.clone());
                    editor.skip_mtime_check = false;
                }
                if let Some(path) = file.path().as_local().map(std::path::Path::to_path_buf) {
                    // Збережений конф-файл діє одразу (DR-055).
                    self.conf_saved_in_editor(&path, cx);
                }
                // Копія файла Pult — текст на місце (OP-5.6).
                self.pult_copy_saved(screen, cx);
                if closing {
                    self.finish_close(screen, window, cx);
                }
            }
            // Файл змінив хтось інший: питання — над самим екраном. Закриття
            // (і вихід) показує екран; звичайний F2 на неактивному — питання,
            // коли людина на нього повернеться.
            Ok(Saved::Modified) => {
                if closing && !is_active {
                    self.screens.activate(screen);
                    self.focus_active(window, cx);
                }
                if closing || is_active {
                    self.ask_save_modified(screen);
                } else if let Some(file) = self.file_by_id_mut(screen) {
                    file.pending_question = true;
                }
            }
            // Не вдалось: причина, і на активному одразу Save As — правки цілі
            // в буфері й чернетці (SPEC §45.4); закриття й вихід скасовано.
            Err(err) => {
                self.modals.message("Save", format!("Cannot save file\n{err}"));
                // З'єднання з Opsbox нема (DJ-3.6): Save As теж відмовить —
                // лише повідомлення, закриття й вихід скасовано.
                if matches!(err, mc_vfs::VfsError::Lost(_)) {
                    self.stay_open(screen);
                } else if is_active {
                    self.save_elsewhere(window, cx);
                } else {
                    self.stay_open(screen);
                }
            }
        }
        cx.notify();
    }

    /// «The file has been modified in the meantime. Save anyway?» про екран
    /// `screen`.
    pub(crate) fn ask_save_modified(&mut self, screen: u64) {
        self.modals.show(crate::query::QueryDialog::new("Warning", "The file has been modified in the meantime. Save anyway?".into(), &["&Yes", "&Cancel"], 1, false, move |this, answer, window, cx| {
            this.answer_save_modified(answer == Some(0), screen, window, cx);
        }).boxed());
    }

    /// Відповідь на «The file has been modified in the meantime. Save
    /// anyway?»: Yes — записати, Cancel — ні (і закриття скасовано).
    pub(crate) fn answer_save_modified(&mut self, yes: bool, screen: u64, window: &mut Window, cx: &mut Context<Self>) {
        if !yes {
            self.stay_open(screen);
            return;
        }
        if self.screens.active_id() != screen {
            return;
        }
        if let Some(state) = self.file_mut().and_then(|f| f.editor_mut()) {
            state.skip_mtime_check = true;
        }
        self.save_file(window, cx);
    }

    pub(crate) fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        // Файл без імені (`edit_save_cmd`) — через «Save As».
        // Редактор файла в будь-якому режимі: «Save before close?» питають і
        // з перегляду.
        if self.file().is_some_and(|f| f.editor().is_some() && f.path().is_unnamed()) {
            self.editor_save_as(&EditorSaveAs, window, cx);
            return;
        }
        if self.file().and_then(|f| f.editor()).is_some() {
            self.save_file(window, cx);
            cx.notify();
        }
    }

    /// F-6.5, SH-9.1: `Ctrl+O` перемикає Code layer і Shell layer. Із Code —
    /// туди, де був у Shell востаннє (зазвичай Runs); назад — туди, де був
    /// у Code.
    pub(crate) fn shell(&mut self, _: &Shell, window: &mut Window, cx: &mut Context<Self>) {
        // Зі strip з командою — назад у Code layer, команда працює далі
        // (ST-4.3).
        if self.session.shell.input_terminal().is_some() {
            self.leave_terminal(window, cx);
            return;
        }
        // Клавіші Shell layer — через оболонку: фокус редактора, якого на
        // екрані вже нема, їх би не доніс.
        window.focus(&self.focus, cx);
        // На current screen на весь екран (ST-4.4): terminal команди, з якої
        // людина пішла, — теж, як у MC Ctrl+O веде в subshell.
        let go = self.session.shell.return_to_current();
        self.apply_go(go, cx);
        cx.notify();
    }

    /// Екран останнього файла (SPEC §35.1): Code layer на файлі — він; інакше
    /// останній відвіданий з відкритих; інакше наймолодший відкритий.
    fn last_file_index(&self) -> Option<usize> {
        if matches!(self.screen(), Screen::File(_)) {
            return Some(self.screens.active_index());
        }
        self.screens
            .trail()
            .filter_map(|id| self.screen_index(id))
            .find(|index| matches!(self.screens.get(*index), Some(Screen::File(_))))
            .or_else(|| self.screens.iter().rposition(|s| matches!(s, Screen::File(_))))
    }

    /// F2 (`ShowShell`): останній shell. У Shell layer F2 — список shells.
    pub(crate) fn show_shell(&mut self, _: &ShowShell, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.shell.input_terminal().is_none() {
            self.shell(&Shell, window, cx);
        }
    }

    /// F3 (`ViewLast`): останній файл у Viewer; файлів нема — нічого.
    pub(crate) fn view_last(&mut self, _: &ViewLast, window: &mut Window, cx: &mut Context<Self>) {
        self.goto_last_file(false, window, cx);
    }

    /// F4 (`EditLast`): останній файл в Editor.
    pub(crate) fn edit_last(&mut self, _: &EditLast, window: &mut Window, cx: &mut Context<Self>) {
        self.goto_last_file(true, window, cx);
    }

    fn goto_last_file(&mut self, edit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.last_file_index() else {
            return;
        };
        self.leave_terminal(window, cx);
        self.switch_screen(index, window, cx);
        let Some(path) = self.file().map(|file| file.path().clone()) else { return };
        let screen = self.screens.active_id();
        let request = if edit { crate::open::OpenRequest::edit(path) } else { crate::open::OpenRequest::view(path) };
        self.open_file(request.screen(screen), window, cx);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// F2 в Editor (`SaveModified`): є незбережене — зберегти; інакше
    /// клавіша далі — у Shell layer (SPEC §35.2).
    pub(crate) fn save_modified(&mut self, _: &SaveModified, window: &mut Window, cx: &mut Context<Self>) {
        let writing = self.file().is_some_and(|file| {
            file.saving.as_ref().is_some_and(|version| file.editor().is_some_and(|state| state.version(cx) == *version))
        });
        if self.file().is_some_and(|file| file.modified(cx)) && !writing {
            self.save(&Save, window, cx);
        } else {
            cx.propagate();
        }
    }

    /// Із Shell layer — у Code, туди, де був.
    pub(crate) fn leave_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // З екрана Shell layer чи зі strip з командою (ST-4.3).
        if self.session.shell.hide().is_none() {
            return;
        }
        self.focus_active(window, cx);
        cx.notify();
    }
}

/// Кодування редактора за іменем iconv; `None` — UTF-8 чи невідоме iconv.
pub(crate) fn charset_named(name: &str) -> Option<mc_editor::Charset> {
    mc_editor::Charset::named(name)
}

/// `get_hotkey` (`selcodepage.c`): `0`–`9`, далі `a`–`z`.
pub(crate) fn codepage_hotkey(n: usize) -> char {
    if n <= 9 {
        (b'0' + n as u8) as char
    } else {
        (b'a' + (n - 10) as u8) as char
    }

}

impl McShell {
    /// Редактор змінився: підсвітка виділення й перемальовування рядка стану.
    /// Дія людини: кольори шматка на розібраних репліках — геть (FO-7.5).
    pub(crate) fn chunk_colors_settle(&mut self, cx: &mut Context<Self>) {
        for screen in self.screens.iter_mut() {
            if let Screen::File(file) = screen {
                for state in file.zed_editors_mut() {
                    state.chunk_colors_settle(cx);
                }
            }
        }
    }

    pub(crate) fn editor_observed(&mut self, cx: &mut Context<Self>) {
        let marked = self.theme.editor_marked;
        let style = gpui::HighlightStyle {
            color: Some(marked.fg),
            background_color: Some(marked.bg),
            ..Default::default()
        };
        for screen in self.screens.iter_mut() {
            if let Screen::File(file) = screen {
                for state in file.zed_editors_mut() {
                    state.sync_block(style, cx);
                    // Кольори шматка, поки репліку не розібрано (FO-7.5).
                    state.chunk_colors(cx);
                }
            }
        }
        cx.notify();
    }

    fn with_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut mc_editor::McEditor, &mut Window, &mut Context<Self>),
    ) {
        let state = match self.file_mut() {
            Some(file) if file.mode() == crate::views::FileMode::Edit => file.editor_mut(),
            Some(file) => match file.view_mut() {
                Some(crate::views::FileView::Source(state)) => Some(state.as_mut()),
                _ => None,
            },
            None => None,
        };
        if let Some(state) = state {
            f(state, window, cx);
            // Виділення могло змінитися без правки тексту — підсвітити.
            self.editor_observed(cx);
        }
    }

    pub(crate) fn block_mark(&mut self, _: &BlockMark, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, _, cx| e.mark_toggle(mc_editor::MarkKind::Stream, cx));
    }

    pub(crate) fn block_mark_column(&mut self, _: &BlockMarkColumn, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, _, cx| e.mark_toggle(mc_editor::MarkKind::Column, cx));
    }

    pub(crate) fn mark_move(&mut self, action: &MarkMove, window: &mut Window, cx: &mut Context<Self>) {
        let (kind, motion) = (action.kind, action.motion);
        self.with_editor(window, cx, |e, w, cx| e.mark_move(kind, motion, w, cx));
    }

    /// Ctrl+PgUp і Ctrl+PgDn у редакторі (`CK_TopOnScreen`, `CK_BottomOnScreen`,
    /// `mc.default.keymap:284–285`): курсор на перший чи останній рядок екрана.
    pub(crate) fn editor_move(&mut self, action: &EditorMove, window: &mut Window, cx: &mut Context<Self>) {
        let motion = action.motion;
        self.with_editor(window, cx, |e, w, cx| e.move_plain(motion, w, cx));
    }

    pub(crate) fn block_paste(&mut self, _: &BlockPaste, window: &mut Window, cx: &mut Context<Self>) {
        let after = self.conf.config().editor.cursor_after_inserted_block;
        self.with_editor(window, cx, |e, w, cx| e.paste(after, w, cx));
    }

    pub(crate) fn block_delete(&mut self, _: &BlockDelete, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.block_delete(w, cx));
    }

    pub(crate) fn block_invert(&mut self, _: &BlockInvert, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, _, cx| e.invert_marks(cx));
    }

    pub(crate) fn block_copy(&mut self, _: &BlockCopy, window: &mut Window, cx: &mut Context<Self>) {
        let after = self.conf.config().editor.cursor_after_inserted_block;
        self.with_editor(window, cx, |e, w, cx| e.block_copy(after, w, cx));
    }

    pub(crate) fn block_move(&mut self, _: &BlockMove, window: &mut Window, cx: &mut Context<Self>) {
        let after = self.conf.config().editor.cursor_after_inserted_block;
        self.with_editor(window, cx, |e, w, cx| e.block_move(after, w, cx));
    }

    pub(crate) fn block_remove(&mut self, _: &BlockRemove, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.block_remove(w, cx));
    }

    pub(crate) fn block_mark_word(&mut self, _: &BlockMarkWord, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.mark_preset(mc_editor::MarkPreset::Word, w, cx));
    }

    pub(crate) fn block_mark_line(&mut self, _: &BlockMarkLine, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.mark_preset(mc_editor::MarkPreset::Line, w, cx));
    }

    pub(crate) fn block_mark_all(&mut self, _: &BlockMarkAll, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.mark_preset(mc_editor::MarkPreset::All, w, cx));
    }

    pub(crate) fn block_unmark(&mut self, _: &BlockUnmark, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.mark_preset(mc_editor::MarkPreset::Unmark, w, cx));
    }

    /// ← і → у редакторі: у відступі — кроком fake half tabs.
    pub(crate) fn editor_left(&mut self, _: &EditorLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.step(false, w, cx));
    }

    pub(crate) fn editor_right(&mut self, _: &EditorRight, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.step(true, w, cx));
    }

    /// Backspace і Delete у редакторі: у відступі — цілий крок fake half tabs.
    pub(crate) fn editor_backspace(&mut self, _: &EditorBackspace, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.delete_char(false, w, cx));
    }

    pub(crate) fn editor_delete(&mut self, _: &EditorDelete, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.delete_char(true, w, cx));
    }

    /// Alt+K (`CK_Bookmark`).
    pub(crate) fn editor_bookmark(&mut self, _: &EditorBookmark, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, _, cx| e.toggle_bookmark(cx));
    }

    /// Alt+O (`CK_BookmarkFlush`).
    pub(crate) fn editor_bookmark_flush(&mut self, _: &EditorBookmarkFlush, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, _, cx| e.flush_bookmarks(cx));
    }

    /// Alt+J (`CK_BookmarkNext`).
    pub(crate) fn editor_bookmark_next(&mut self, _: &EditorBookmarkNext, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.bookmark_step(true, w, cx));
    }

    /// Alt+I (`CK_BookmarkPrev`).
    pub(crate) fn editor_bookmark_prev(&mut self, _: &EditorBookmarkPrev, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.bookmark_step(false, w, cx));
    }

    /// Alt+[ (B-118): до відкривної дужки блоку.
    pub(crate) fn editor_block_open(&mut self, _: &EditorBlockOpen, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.block_edge(false, w, cx));
    }

    /// Alt+] (B-118): до закривної дужки блоку.
    pub(crate) fn editor_block_close(&mut self, _: &EditorBlockClose, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.block_edge(true, w, cx));
    }

    /// Insert (`CK_InsertOverwrite`): вставка чи заміна.
    pub(crate) fn editor_insert_overwrite(&mut self, _: &EditorInsertOverwrite, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, _, cx| e.toggle_overwrite(cx));
    }

    pub(crate) fn block_store(&mut self, _: &BlockStore, window: &mut Window, cx: &mut Context<Self>) {
        // Вигляд вікна: виділення — зміщеннями у файлі (FO-4.3).
        if self.window_store(cx) {
            return;
        }
        self.with_editor(window, cx, |e, w, cx| e.store(false, w, cx));
    }

    pub(crate) fn block_cut(&mut self, _: &BlockCut, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.store(true, w, cx));
    }

    /// Alt+N: номери рядків — для всіх редакторів, як глобальна опція MC.
    pub(crate) fn editor_show_numbers(&mut self, _: &EditorShowNumbers, _w: &mut Window, cx: &mut Context<Self>) {
        self.conf_update(|config| config.editor.line_numbers = !config.editor.line_numbers, cx);
        cx.notify();
    }

    /// Ctrl+W: перенос рядків — для всіх редакторів; стан — у `[editor] wrap`.
    pub(crate) fn editor_wrap(&mut self, _: &EditorWrap, _w: &mut Window, cx: &mut Context<Self>) {
        self.conf_update(|config| config.editor.wrap = !config.editor.wrap, cx);
    }

    /// Ctrl+S (`edit_syntax_onoff_cmd`, `editcmd.c:846`): підсвітка — для всіх
    /// редакторів, як у MC; стан — у `[editor] syntax_highlighting`.
    pub(crate) fn editor_syntax_onoff(&mut self, _: &EditorSyntaxOnOff, _w: &mut Window, cx: &mut Context<Self>) {
        self.conf_update(|config| config.editor.syntax_highlighting = !config.editor.syntax_highlighting, cx);
    }

    /// Alt+L (`edit_goto_cmd`): «Goto line» / «Enter line:».
    pub(crate) fn editor_goto(&mut self, _: &EditorGoto, _w: &mut Window, cx: &mut Context<Self>) {
        if self.active_editor().is_none() && self.active_source().is_none() {
            return;
        }
        self.modals.show(crate::input_dialog::InputDialog::new("Goto line", "Enter line:".into(), self.history_input(self.file().and_then(|file| file.goto_last.clone()).unwrap_or_default(), 40, "mc.edit.goto-line"), |this, value, window, cx| {
            this.editor_goto_line(value, window, cx);
        }).boxed());
        cx.notify();
    }

    /// Від'ємний номер — від кінця (`l = lines + l + 2`).
    pub(crate) fn editor_goto_line(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(goto) = crate::goto::editor(&value) else {
            return;
        };
        if let Some(file) = self.file_mut() {
            file.goto_last = Some(value);
        }
        // Вікно файла: рядок шукає Opsbox (`lineOffset`, FO-4.2), а ціль поза
        // вікном — нове вікно (FO-4.5).
        if self.file().is_some_and(|file| file.window.is_some()) {
            self.window_goto(goto, window, cx);
            return;
        }
        let Some(state) = self.active_editor().or(self.active_source()) else {
            return;
        };
        // `buffer.lines` MC — кількість переносів, а `status().lines` —
        // рядків, на один більше.
        let newlines = (state.status(window, cx).lines as u64).saturating_sub(1);
        if let Some(line) = goto.line_in(newlines) {
            state.goto_line(line.min(u64::from(u32::MAX)) as u32, window, cx);
        }
        cx.notify();
    }

    /// Shift+F4 у панелі, Ctrl+N у редакторі (`edit_cmd_new`): з «Ask new
    /// file name» — ім'я запитом «Edit file», інакше — буфер без імені.
    pub(crate) fn edit_new(&mut self, _: &EditNew, window: &mut Window, cx: &mut Context<Self>) {
        if self.conf.config().options.ask_filename {
            self.modals.show(crate::input_dialog::InputDialog::new("Edit file", "Enter file name:".into(), self.history_input("", 40, "mc.edit.load"), |this, value, window, cx| {
                this.edit_new_done(value, window, cx);
            }).boxed());
            cx.notify();
            return;
        }
        self.open_file(crate::open::OpenRequest::edit(mc_vfs::DocPlace::Unnamed), window, cx);
    }

    pub(crate) fn edit_new_done(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        let path = if value.trim().is_empty() {
            mc_vfs::DocPlace::Unnamed
        } else {
            match self.resolve_screen_path(&value) {
                Ok(path) => mc_vfs::DocPlace::Path(path),
                Err(bad) => {
                    self.modals.error(bad.to_string());
                    cx.notify();
                    return;
                }
            }
        };
        self.open_file(crate::open::OpenRequest::edit(path), window, cx);
    }
}

/// Гачок у комірці `(x, top)`: ↩ (`right == false`) — згори справа вниз до
/// середини і вліво, зі стрілкою вліво; ↪ (`right == true`) — дзеркально.
/// Прямокутниками на цілих пікселях пристрою, як псевдографіка термінала.
#[allow(clippy::too_many_arguments)]
fn paint_hook(
    window: &mut Window,
    metrics: &mc_text::TextMetrics,
    x: Pixels,
    top: Pixels,
    cell: Pixels,
    line: Pixels,
    t: Pixels,
    right: bool,
    color: gpui::Hsla,
) {
    let snap = |v: Pixels| metrics.snap(v);
    let rect = |window: &mut Window, x0: Pixels, y0: Pixels, x1: Pixels, y1: Pixels| {
        let (x0, y0, x1, y1) = (snap(x0), snap(y0), snap(x1), snap(y1));
        if x1 > x0 && y1 > y0 {
            window.paint_quad(gpui::fill(
                gpui::Bounds::new(gpui::point(x0, y0), gpui::size(x1 - x0, y1 - y0)),
                color,
            ));
        }
    };
    let near = x + cell * 0.15;
    let far = x + cell * 0.8;
    let upper = top + line * 0.25;
    let middle = top + line * 0.6;
    // Стовпчик гачка — з боку, звідки лінія приходить; стрілка — з іншого.
    let (post, tip) = if right { (near, far) } else { (far, near) };
    rect(window, post, upper, post + t, middle + t);
    rect(window, near.min(far), middle, near.max(far) + t, middle + t);
    // Вістря: трикутник зі смужок, що звужуються до кінчика.
    let head = (cell * 0.3).max(t * 2.);
    let steps = (f32::from(head) * metrics.scale).round().max(1.) as usize;
    let step = head / steps as f32;
    for k in 0..steps {
        let reach = step * k as f32;
        let half = step * (k + 1) as f32;
        let (x0, x1) = if right { (tip - reach - step, tip - reach) } else { (tip + reach, tip + reach + step) };
        rect(window, x0, middle + t * 0.5 - half, x1, middle + t * 0.5 + half);
    }
}

/// Рядок Code layer у списку екранів (EK-3.5): пункт списку сесії з екраном
/// у вікні чи без, або місцевий екран.
pub(crate) enum CodeRow {
    Entry(mc_session::document::EntryInfo, Option<u64>),
    Screen(u64),
}

/// Знімок рядків списку екранів: що бере вибір.
enum Chosen {
    Shell(Vec<crate::runs::ShellScreen>),
    Code(Vec<CodeRow>),
}
