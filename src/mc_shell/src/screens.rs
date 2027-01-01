//! Екрани: перегляд, редактор, diff, термінал (§3.2, §16, §18, §19, §20).
//!
//! Файловий менеджер — нульовий екран, він не закривається (F-12.3).

use super::*;

mod stack;
pub(crate) use stack::{PANELS, Screens};
use crate::open::AfterClose;

/// Ціль фокуса за показаним (RH-2.1).
#[derive(Clone, PartialEq)]
pub(crate) enum FocusTarget {
    /// Оболонка вікна: панелі, переглядач, Shell layer.
    Shell,
    /// Редактор Zed активного екрана.
    Editor(gpui::FocusHandle),
}

impl McShell {
    /// Поріг «File is too large» — один для будь-якого табору й місця
    /// (`filesize_threshold`, SPEC instant-open FO-10.1).
    pub(crate) fn edit_threshold(&self) -> u64 {
        self.conf.config().editor.filesize_threshold()
    }

    /// Розмір понад поріг «File is too large» (FO-10). Нуль — «без межі», як
    /// у протоколі (`sizeLimit`, PT-5.9): Pult і Opsbox читають поріг однаково
    /// (SPEC first-stage-edit FS-5.1, §26.1).
    pub(crate) fn too_large(&self, size: u64) -> bool {
        let threshold = self.edit_threshold();
        threshold > 0 && size > threshold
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

/// «Choose syntax highlighting» (`syntax.c`): `LIST_LINES`, `MAX_ENTRY_LEN`,
/// `N_DFLT_ENTRIES`.
pub(crate) const SYNTAX_TITLE: &str = "Choose syntax highlighting";
const SYNTAX_LIST_LINES: usize = 14;
const SYNTAX_ENTRY_LEN: usize = 40;
const SYNTAX_DEFAULT_ENTRIES: usize = 2;

/// Знакомісця `file_label` перед назвою.
const LABEL: usize = "Edit: (*) ".len();

/// Рядок файла в списку екранів: режим, чи є незбережене, назва.
fn file_label(mode: crate::views::FileMode, modified: bool, name: &str) -> String {
    let mode = match mode {
        crate::views::FileMode::Edit => "Edit",
        crate::views::FileMode::View => "View",
    };
    format!("{mode}: {} {name}", if modified { "(*)" } else { "   " })
}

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
        let from = self.screens.panels_shown().then_some(self.active);
        let id = self.screens.push(screen);
        if let Some(file) = self.file_by_id_mut(id) {
            file.from = from;
        }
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

    /// Екран знято не закриттям, а скиданням сесії (OP-6.4): відпускати
    /// нічого — те, що живе в сесії Opsbox, закриває кінець сесії.
    pub(crate) fn screen_dropped(&mut self, mut screen: Screen, cx: &mut Context<Self>) {
        self.release_screen(&mut screen, false, cx);
    }

    /// Один перелік відпускання екрана (EN-14.3): на закритті (`closing`) —
    /// те, що живе в сесії Opsbox: пункт списку з реплікою документа й
    /// команда фільтрованого перегляду (`forgetFilter`). На скиданні сесії їх
    /// не закривають (§0.4, п. 3): це робить кінець сесії в Opsbox; lscode
    /// документів не синхронізує, тож закривати в ньому нічого.
    fn release_screen(&mut self, screen: &mut Screen, closing: bool, cx: &mut Context<Self>) {
        let Screen::File(file) = screen else { return };
        if !closing {
            return;
        }
        // Екран — кеш пункту списку сесії: закрито екран — закрито пункт
        // (bigjob screen-cache EK-3.4). Без з'єднання — у черзі сесії.
        if let Some(close) = file.close_entry(false, None) {
            self.debts.owe(close, cx);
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
        // Вивід Run у Viewer: F3 — назад у Runs (SH-9.8); Run, якого Viewer
        // більше не тримає, відпускає `settle_runs` (RH-1.3).
        if let Some(run) = self.session.shell.runs.list.iter_mut().find(|run| run.viewer().is_some_and(|view| view.screen == Some(closed_id))) {
            let back = run.viewer().is_some_and(|view| view.back);
            run.set_viewer(None);
            if back {
                self.show_shell_screen(crate::runs::ShellScreen::Runs);
            }
        }
        cx.notify();
    }

    pub(crate) fn screen_title(screen: &Screen) -> String {
        match screen {
            Screen::Panels => "File manager".into(),
            Screen::File(file) => file.shown_name(),
            // `dview_get_title`: `Diff:` і обидві назви через ` | `.
            Screen::Diff(state) => format!(
                "Diff:{}{} | {}{}",
                if state.side(0).merged() { " (*) " } else { "     " },
                state.side(0).path().display(),
                if state.side(1).merged() { " (*) " } else { "     " },
                state.side(1).path().display()
            ),
        }
    }

    pub(crate) fn screen_next(&mut self, _: &ScreenNext, _w: &mut Window, cx: &mut Context<Self>) {
        self.screen_step(1, _w, cx);
    }

    pub(crate) fn screen_prev(&mut self, _: &ScreenPrev, _w: &mut Window, cx: &mut Context<Self>) {
        self.screen_step(-1, _w, cx);
    }

    /// Ctl-] / Ctl-[ — по колу серед екранів поточного шару: у Code — лише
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
            cx.notify();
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
        }
    }

    /// Кому належить клавіатура за показаним (RH-2.1): екран Shell layer і
    /// strip з командою (ST-7.1) — оболонці; редактор у режимі редагування —
    /// його редактору Zed; решта — оболонці.
    pub(crate) fn focus_target(&self, cx: &App) -> FocusTarget {
        if self.session.shell.input_terminal().is_some() {
            return FocusTarget::Shell;
        }
        match self.active_editor() {
            Some(state) => FocusTarget::Editor(state.editor.focus_handle(cx)),
            None => FocusTarget::Shell,
        }
    }

    /// Фокус — тому, що показано (`focus_target`). Фокус схованого редактора
    /// не доносив би клавіш ні до кого (Alt-`, Alt-{ / Alt-}, F12 з
    /// редактора). Виділення по сітці екрана — лише свого екрана. Ціль
    /// запам'ятовується: `settle` кличе це сам, щойно показане змінилось.
    pub(crate) fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selection = None;
        let target = self.focus_target(cx);
        match &target {
            FocusTarget::Shell => window.focus(&self.focus, cx),
            FocusTarget::Editor(handle) => window.focus(handle, cx),
        }
        self.focused = Some(target);
        if self.session.shell.input_terminal().is_none() {
            // Людина повернулась на екран першого етапу, черга якого чекала
            // (FS-3.2): підміна — тепер, наступним тактом.
            self.stage_settle_active(cx);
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
        // `Delete` закриває Shell чи Runs рядка — за тим самим знімком; у
        // списку Code layer закривати нічого, і розділу keymap у нього нема.
        let (screens, keys) = match &chosen {
            Chosen::Shell(screens) => (screens.clone(), crate::chooser::ChooserKeys::Rows("shellscreens")),
            Chosen::Code(_) => (Vec::new(), crate::chooser::ChooserKeys::Plain),
        };
        self.modals.show(
            crate::chooser::ChooserDialog::new("Screens", items, move |this, end, window, cx| this.screen_chosen(chosen, end, window, cx))
                .keys(keys)
                .on_key(move |this, command, index, list, _, cx| this.screen_list_key(&screens, command, index, list, cx))
                .selected(selected)
                .window(rows, cols)
                .boxed(),
        );
        cx.notify();
    }

    /// `Delete` у списку екранів (SH-11.1, SL-12.5): закрити Shell чи Runs
    /// рядка тим самим шляхом, що Ctl-W; Run screen закриттям не
    /// закривається.
    fn screen_list_key(&mut self, screens: &[crate::runs::ShellScreen], command: crate::chooser::RowCommand, index: usize, list: crate::modals::Ticket, cx: &mut Context<Self>) {
        let Some(item) = screens.get(index).copied().filter(|item| command == crate::chooser::RowCommand::Delete && self.shell_items().contains(item)) else { return };
        match item {
            crate::runs::ShellScreen::Shell(id) => {
                self.dismiss(list, cx);
                self.close_shell(id, cx);
            }
            crate::runs::ShellScreen::Runs => {
                self.dismiss(list, cx);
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
        let mode = match entry.how {
            mc_session::document::EntryHow::Edit => crate::views::FileMode::Edit,
            _ => crate::views::FileMode::View,
        };
        file_label(mode, entry.dirty, &mc_text::trim_left(&entry.place.title(), width.saturating_sub(LABEL)))
    }

    /// Вибір у «Choose codepage»: перший рядок — без перекодування.
    fn codepage_chosen(&mut self, index: usize, chosen: String, window: &mut Window, cx: &mut Context<Self>) {
        let codepage = index.checked_sub(1);
        let name = codepage.and_then(|i| mc_viewer::CODEPAGES.get(i)).map_or("", |(n, _)| *n);
        let refusal = format!("Cannot translate from {chosen}");
        // Сторінки, якої iconv не знає, нема — і формат не міняється ніде (R-12).
        let Ok(charset) = charset_named(name) else {
            self.modals.error(refusal);
            return;
        };
        // Ворота дзеркала зачинено — сторінка не міняється ніде (TS-13.1,
        // DJ-3.6): редактор не перекодовується раніше, ніж відмовить Opsbox
        // (R-05).
        if self.active_editor().is_some()
            && let Some(doc) = self.active_document()
            && !doc.mirror.is_open()
        {
            self.modals.message("Codepage", mc_session::document::NO_CONNECTION);
            return;
        }
        let opsbox_name = if name == "UTF-8" { "" } else { name };
        // Незмінений буфер документа перекодовує Opsbox, як перечитування, і
        // формат міняється лише з його згодою: байти, що новою сторінкою не
        // складаються, — відмова, і редактор лишає свою сторінку (R-12).
        // Текст прийде від Opsbox.
        let clean_doc = self.active_document().is_some() && self.active_editor().is_some_and(|editor| !editor.is_dirty(cx));
        if clean_doc {
            let Some(doc) = self.active_document() else { return };
            match doc.mirror.set_charset(opsbox_name) {
                Ok(set) => {
                    let screen = self.active_screen();
                    cx.spawn(async move |this, cx| {
                        let done = set.await;
                        this.update(cx, |this, cx| {
                            match done {
                                Ok(()) => {
                                    if let Some(editor) = this.file_by_id_mut(screen).and_then(|file| file.editor_mut()) {
                                        editor.set_charset_only(charset);
                                    }
                                }
                                Err(_) => {
                                    this.modals.error(refusal);
                                }
                            }
                            cx.notify();
                        })
                        .ok();
                    })
                    .detach();
                }
                Err(err) => {
                    self.modals.message("Codepage", err.to_string());
                }
            }
            return;
        }
        if let Some(editor) = self.active_editor_mut() {
            if !editor.set_charset(charset, window, cx) {
                self.modals.error(refusal);
            } else if let Some(doc) = self.active_document() {
                // Сторінкою пише Opsbox; текст уже змінили правки. З'єднання
                // нема — відмова одразу (DJ-3.6).
                match doc.mirror.set_charset(opsbox_name) {
                    Ok(set) => cx.spawn(async move |_, _| {
                        if let Err(err) = set.await {
                            log::warn!("codepage: {err}");
                        }
                    })
                    .detach(),
                    Err(err) => {
                        self.modals.message("Codepage", err.to_string());
                    }
                }
            }
        } else if let Some(viewer) = self.active_text_viewer_mut()
            && !viewer.set_codepage(codepage)
        {
            self.modals.error(refusal);
        }
    }

    /// Заголовок екрана в списку (`*_get_title`): файл — `file_label`, Diff —
    /// своїм заголовком.
    fn screen_label(&self, index: usize, width: usize, cx: &Context<Self>) -> String {
        let Some(screen) = self.screens.get(index) else { return String::new() };
        match screen {
            Screen::File(file) => file_label(file.mode(), file.modified(cx), &file.name(width.saturating_sub(LABEL), cx)),
            other => Self::screen_title(other),
        }
    }

    /// Рядок стану кольором `status_bar`, а знак у колонці `modified_at` —
    /// кольором помилки теми: незбережене видно однаково в редакторі й у
    /// переглядачі буфера (bigjob doc-journal DJ-5.1, DJ-5.2).
    pub(crate) fn status_row(&self, line: String, modified_at: Option<usize>, columns: usize) -> AnyElement {
        status_element(&self.metrics, (self.theme.status_bar, self.theme.error), line, modified_at, columns)
    }

    pub(crate) fn screen_close(&mut self, _: &ScreenClose, window: &mut Window, cx: &mut Context<Self>) {
        // Shell layer (SL-12.5, SL-10.2): Ctl-W закриває screen Shell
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
        // Спливне вікно редактора (підказка Alt-h, доповнення) закривається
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
        self.close_active_then(AfterClose::Nothing, window, cx);
    }

    /// Крок закриття активного екрана; закритий, він покаже `next` (FileNext).
    pub(crate) fn close_active_then(&mut self, next: AfterClose, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.screens.active_id();
        match self.close_step(id, next, window, cx) {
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
    /// екран показує далі `next` — сусідній файл (FileNext); закриття, що
    /// чекає запису, несе його в екрані (SPEC save-end SE-3.1).
    pub(crate) fn close_step(&mut self, id: u64, next: AfterClose, window: &mut Window, cx: &mut Context<Self>) -> CloseStep {
        // Закриття вже чекає запису після «Save before close?» Yes: нічого не
        // переписується (R-202).
        if self.file_by_id(id).is_some_and(crate::views::FileScreen::closing) {
            return CloseStep::Pending;
        }
        // Перший етап F4 з правками в черзі (FS-3.4): те саме питання, що в
        // зміненого редактора, а відповідь веде черга — Yes чекає репліку.
        if self.file_by_id(id).is_some_and(|file| file.stage_edits()) {
            return CloseStep::Ask(self.stage_close_question(id, next, cx));
        }
        let Some(screen) = self.screen_by_id(id) else {
            return CloseStep::Closed;
        };
        match screen {
            Screen::Panels => CloseStep::Closed,
            // Відмовляє лише запис злиття (EN-14.2): перечитування, що йде,
            // закриттю не заважає (R-79).
            Screen::Diff(state) if state.work == crate::diff_view::DiffWork::Writing => CloseStep::Busy,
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
            // Злитого нема: кінець порівняння — лише кінець порівняння буфера
            // (DS-2.1).
            Screen::Diff(_) => {
                self.diff_finish(id, crate::diff_view::Finish::Save, cx);
                self.close_now(id, AfterClose::Nothing, window, cx);
                CloseStep::Closed
            }
            // «Close file» (`edit_ok_to_quit`, `editcmd.c:1508`): `query_set_sel
            // (2)` — фокус на Cancel; Esc — Cancel.
            Screen::File(file) if file.closing_loses(cx) => {
                let prompt = format!("File {} was modified.\nSave before close?", file.name(usize::MAX, cx));
                CloseStep::Ask(
                    crate::query::QueryDialog::new("Close file", prompt, &crate::modal::QUERY_YES_NO_CANCEL, 2, false, move |this, answer, window, cx| {
                        this.answer_close_file(id, answer.unwrap_or(2), next, window, cx)
                    })
                    .boxed(),
                )
            }
            Screen::File(_) => {
                self.close_now(id, next, window, cx);
                CloseStep::Closed
            }
        }
    }

    /// Відповідь на «Quit» переглядача різниць `id`: 0 — зберегти, 1 —
    /// повернути файли з копій. Обидві закривають переглядач; Esc — те саме,
    /// що No. Під час виходу — далі наступний екран, що питає.
    pub(crate) fn answer_diff_quit(&mut self, id: u64, answer: usize, window: &mut Window, cx: &mut Context<Self>) {
        let how = if answer == 0 { crate::diff_view::Finish::Save } else { crate::diff_view::Finish::Discard };
        // Кінець — до закриття екрана, однією послідовністю (DS-2.1).
        self.diff_finish(id, how, cx);
        self.close_now(id, AfterClose::Nothing, window, cx);
    }

    /// Робить активним екран `index`.
    pub(crate) fn switch_screen(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.screens.activate_at(index);
        self.focus_active(window, cx);
    }

    /// Видимий екран змінився (I-20.5a, R-26): подія переходу стану, а не
    /// шляху перемикання. Видимий екран визначають разом стек екранів Code
    /// layer і показ Shell layer, тож зміна ловиться в кожному `settle` —
    /// з будь-якого шляху (Ctl-[, список, Ctl-o, повернення з Run screen).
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
        // Половину питають за буфером редактора зараз (DS-1.3): правка в ньому
        // без F2 — теж зміна сторони (I-20.3, SS-2.8, R-92), а редактор, з
        // буфера якого її прочитано, закрили без запису — показано відкинуте
        // (R-22).
        if let Screen::Diff(state) = self.screen()
            && state.work == crate::diff_view::DiffWork::Idle
        {
            let id = self.screens.active_id();
            let buffers = self.diff_buffers(id, cx);
            if self.diff_by_id(id).is_some_and(|state| state.stale_now(&buffers)) {
                self.diff_refresh(id, None, false, cx);
                return;
            }
        }
        if let Screen::Diff(state) = self.screen()
            && state.work == crate::diff_view::DiffWork::Idle
            && self.quiet().is_some()
        {
            // Чи файли ще ті самі, питаємо Opsbox; змінені — перечитати.
            let (paths, seen) = (state.paths(), state.disk_seen());
            // Перечитується той самий переглядач, і лише поки він згори:
            // звіряється номер екрана.
            let id = self.screens.active_id();
            cx.spawn(async move |this, cx| {
                if crate::diff_view::DiffState::is_stale(seen).await {
                    this.update(cx, |this, cx| {
                        if this.screens.active_id() == id
                            && this.diff_by_id(id).is_some_and(|state| state.paths() == paths && state.work == crate::diff_view::DiffWork::Idle)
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

    /// Відповідь на «Close file»: 0 — зберегти й закрити, 1 — закрити без
    /// збереження, 2 — лишитися в редакторі. Закритий екран покаже `next`
    /// (FileNext).
    pub(crate) fn answer_close_file(&mut self, screen: u64, answer: usize, next: AfterClose, window: &mut Window, cx: &mut Context<Self>) {
        // Екрана вже нема (скидання сесії зняло й питання): відповідати
        // нікому.
        if self.file_by_id(screen).is_none() {
            return;
        }
        match answer {
            0 => {
                // Запис іде з екрана, про який питали, але Save As — діалог над
                // активним: питали про інший — «Yes» до нього не дійшла б,
                // екран лишається відкритим (R-345).
                if self.screens.active_id() != screen {
                    self.stay_open(screen);
                    cx.notify();
                    return;
                }
                // Закриття — коли запис скінчиться вдало (і після питань
                // запису): продовження несе екран (SPEC save-end SE-3.1).
                if let Some(file) = self.file_by_id_mut(screen) {
                    file.await_close(next);
                }
                // Файл без імені — «Save As» з тим самим продовженням: вдалий
                // запис закриває екран, а кожна гілка без запису — `stay_open`
                // (`editcmd.c:1550`, I-3.3b, quit-debts QD-2.3, R-71).
                if self.file_by_id(screen).is_some_and(|f| f.editor().is_some() && f.path().is_unnamed()) {
                    self.save_as_screen(screen, false, window, cx);
                } else {
                    self.save_screen(screen, false, window, cx);
                }
                cx.notify();
            }
            // Без збереження: і чернетку геть — від змін відмовились.
            1 => {
                let pos = self.screen_position(screen, window, cx);
                self.position_closed(screen, pos.as_ref());
                if let Some(close) = self.file_by_id_mut(screen).and_then(|file| file.close_entry(true, pos)) {
                    self.debts.owe(close, cx);
                }
                self.close_now(screen, next, window, cx);
            }
            // Cancel — лишитися; сусідній файл (FileNext) не відкривається.
            _ => {
                self.stay_open(screen);
                cx.notify();
            }
        }
    }

    /// Запис, якого чекало закриття екрана `id`, скінчився вдало: закрити
    /// екран, активний він чи ні (OP-4.4), і показати те, що чекало, —
    /// сусідній файл (FileNext).
    pub(crate) fn finish_close(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.file_by_id_mut(id).map(crate::views::FileScreen::take_close).unwrap_or_default();
        self.close_now(id, next, window, cx);
    }

    /// Закрити екран `id` (запис скінчився чи не потрібен, злиття вирішено):
    /// позиція, закриття і далі — `next`.
    fn close_now(&mut self, id: u64, next: AfterClose, window: &mut Window, cx: &mut Context<Self>) {
        // Позиція — у закриття пункту (PT-5.11).
        let pos = self.screen_position(id, window, cx);
        self.position_closed(id, pos.as_ref());
        // Закриття пункту з позицією — справа, яку вихід чекає (QD-1.3).
        if let Some(close) = self.file_by_id_mut(id).and_then(|file| file.close_entry(false, pos)) {
            self.debts.owe(close, cx);
        }
        let place = self.file_by_id(id).and_then(|file| Some((file.landing()?.clone(), file.from)));
        self.close_screen_id(id, cx);
        self.focus_active(window, cx);
        match next {
            AfterClose::Nothing => {}
            AfterClose::View(path) => self.open_file(crate::open::OpenRequest::view(path), window, cx),
            AfterClose::Land => {
                if let Some((path, from)) = place {
                    self.land_on(&path, from, cx);
                }
            }
        }
        cx.notify();
    }

    /// Панель — на файл, який щойно закрили клавішею F3 (I-18.11): та, з якої
    /// його відкрили, стає активною. Лише коли закриття привело на панелі:
    /// Runs, результати Find чи інший файл — це вже «туди, звідки відкрили».
    fn land_on(&mut self, path: &mc_vfs::VfsPath, from: Option<crate::Side>, cx: &mut Context<Self>) {
        let elsewhere = !self.screens.panels_shown() || self.session.shell.input_terminal().is_some() || self.modals.top_is::<crate::find_dialog::FindResults>();
        if elsewhere {
            return;
        }
        // Панель, з якої відкрили, могла стати Info чи Quick view.
        let side = from.filter(|side| self.panels[side.index()].mode == crate::navigation::PanelMode::Listing).unwrap_or(self.active);
        self.set_active(side, cx);
        // Файл уже в списку (і в панелізованому) — лише курсор: без читання
        // каталогу, як і має бути у F3, ↓, F3.
        let list = &mut self.panels[side.index()].list;
        if let Some(index) = list.entries().iter().position(|entry| entry.path() == *path) {
            list.move_to(index);
            return;
        }
        // Каталогу файла вже нема — ставити нема на що: панель лишається в
        // останньому каталозі своєї історії, тобто де стояла.
        if let Some(dir) = path.parent() {
            self.navigate_selecting(side, crate::panelload::Nav::Place(dir), path.file_name(), cx);
        }
    }

    /// Екран `id` лишається відкритим: людина чи запис скасували закриття
    /// (OP-4.4). Закриття, що чекало запису, і сусідній файл після нього
    /// знято. Вихід — не продовження екрана: його не скасовує (SPEC save-end
    /// SE-3.3, R-506).
    pub(crate) fn stay_open(&mut self, id: u64) {
        if let Some(file) = self.file_by_id_mut(id) {
            file.keep_open();
        }
    }

    /// Екран, що тримає документ файла `path` на хості: у редагуванні чи під
    /// переглядом.
    pub(crate) fn document_screen(&self, path: &std::path::Path) -> Option<u64> {
        self.screens.with_ids().find_map(|(id, screen)| match screen {
            Screen::File(file) if file.host_path() == Some(path) && file.doc_body().is_some() => Some(id),
            _ => None,
        })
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
        // Результати Find нагорі — адресат клавіші вони, а не екран під ними
        // (R-156): знахідка-файл — на рядку збігу; нема файла — нічого (R-69).
        if let Some(pick) = self.find_results_pick() {
            if let Some((path, at)) = pick {
                // Результати лишаються на стеку, поки екран файла не
                // відкрито: новий екран відкладає їх сам (`push_screen`), а
                // вже відкритий — тут.
                let mut request = crate::open::OpenRequest::view(path);
                if let Some(at) = at {
                    request = request.at(at);
                }
                self.open_file(request, _w, cx);
                self.shelve_find_results();
            }
            return;
        }
        // View (F3) над файлом: у редагуванні — перегляд того самого файла,
        // у перегляді — закрити файл (DR-065).
        if let Some(file) = self.file() {
            if file.mode() == crate::views::FileMode::Edit {
                let request = crate::open::OpenRequest::view(file.path().clone()).screen(self.screens.active_id());
                self.open_file(request, _w, cx);
            } else {
                self.close_active_then(AfterClose::Land, _w, cx);
            }
            return;
        }
        // «<команда>: exit code N» Run'а не з Prompt ще видно — F3 його вивід
        // (SL-10.3, R-53).
        if self.view_noticed_run(_w, cx) {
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
        // Вигляд вікна — діалог переглядача: рядок, зміщення, відсоток і його
        // історія (I-18.5, FS-4.12, R-223).
        // Вигляд над буфером документа — той самий діалог (SS-2.7, R-87).
        let window_view = self.file().is_some_and(|file| (file.win().is_some() || file.doc().is_some()) && file.mode() == crate::views::FileMode::View);
        let by = match self.file().and_then(crate::views::FileScreen::shown).map_or(crate::views::GotoBy::None, |shown| shown.goto_by()) {
            crate::views::GotoBy::Line if window_view => crate::views::GotoBy::Viewer,
            by => by,
        };
        match by {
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

    /// Простий переглядач і HEX: зсув від колеса чи клавіш.
    pub(crate) fn viewer_shift_rows(&mut self, shift: crate::scrolling::Shift, cx: &mut Context<Self>) {
        use crate::scrolling::Shift;
        self.viewer_step(
            move |viewer| match shift {
                Shift::Rows(by, pace) => viewer.scroll(by as isize, pace),
                Shift::Fingers(by, pace) => viewer.follow(by, pace),
            },
            cx,
        );
    }

    /// Клавіша сторінки простого переглядача: MC гортає на всі рядки вікна
    /// (`mcview_move_up (view, view->data_area.lines)`), тут один рядок лишається
    /// (GL-3.3); `half` — половина (`d`, `u`).
    pub(crate) fn viewer_page(&mut self, down: bool, half: bool, cx: &mut Context<Self>) {
        // Сторінку знає модель переглядача — свого вікна (B-124).
        let Some(rows) = self.active_text_viewer().map(mc_viewer::Viewer::rows) else { return };
        let page = if half { rows / 2 } else { rows - 1 };
        let shift = self.hand.page(down, page.max(1), rows, &crate::scrolling::paces(cx));
        self.viewer_shift_rows(shift, cx);
    }

    pub(crate) fn render_viewer(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let columns = self.metrics.columns_in(window.viewport_size().width);
        // Рядок стану згори, решта — текст: рядка F-клавіш немає (PRD V-2.2).
        let rows = self.file_rows(window);
        let title = self.file().map(crate::views::FileScreen::shown_name).unwrap_or_default();
        let metrics = self.metrics.clone();
        let (mode, lines, status, over) = {
            let Some(viewer) = self.active_text_viewer_mut() else {
                return div().into_any_element();
            };
            viewer.set_window(rows, columns);
            // Малюється показане: воно відстає від місця (GL-1.1).
            let (up, over) = crate::scrolling::above(&viewer.glide, &metrics);
            let lines = viewer.shown_lines(up);
            // Сторінок, яких показ не знайшов, і наступних — просимо.
            self.viewer_fetch(cx);
            let viewer = self.active_text_viewer_mut().expect("переглядач щойно був");
            (
                viewer.mode,
                lines,
                (viewer.dpy_end, viewer.size, viewer.percent(), viewer.top),
                over,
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
        let mut body = div().absolute().left_0().top(-over).flex().flex_col();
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
            .child(self.status_row(status, None, columns))
            .child(div().relative().w_full().h(self.metrics.line_height * rows as f32).overflow_hidden().child(body))
            // У MC коліщатко гортає й переглядач (`mcview_mouse_callback`).
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _, cx| {
                if let Some(shift) = this.hand.wheel(crate::scrolling::wheel_delta(event), 3., &this.metrics, &crate::scrolling::paces(cx)) {
                    this.viewer_shift_rows(shift, cx);
                }
            }))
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
        // Вигляд вікна — спершу простий переглядач, як HEX (FO-4.8, R-80).
        if self.window_to_viewer_codepage(window, cx) {
            return;
        }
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
        let asked = self.active_screen();
        self.modals.show(
            crate::chooser::ChooserDialog::new("Choose codepage", items, move |this, end, window, cx| {
                // Відповідь — екрану, для якого питали (R-580).
                if let crate::chooser::ChooserEnd::Chosen(index) = end
                    && this.active_screen() == asked
                {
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
        // Результати Find нагорі — раніше за екран під ними (R-156).
        let pick = self.find_results_pick();
        // Edit (F4) у перегляді — редагування того самого документа на тому
        // самому екрані, з файлом чи без. Вивід команди й дані без файла
        // пункту сесії не мають: редагувати там нема чого.
        if pick.is_none()
            && let Some(file) = self.file().filter(|file| file.mode() == crate::views::FileMode::View)
        {
            if file.named().is_some() || file.entry().is_some() {
                let request = crate::open::OpenRequest::edit(file.path().clone()).screen(self.screens.active_id());
                self.open_file(request, window, cx);
            }
            return;
        }
        if let Some(pick) = pick {
            let Some((path, at)) = pick else { return };
            // Результати відкладає новий екран (`push_screen`); файл, уже
            // відкритий на екрані, — тут: екран, що був і до запиту. Поріг —
            // той самий, що для F4 з панелі (codeReview261006 #11); архів
            // відкривається «лише читання».
            let before: Vec<u64> = self.screens.with_ids().map(|(id, _)| id).collect();
            let mut request = crate::open::OpenRequest::edit(path).then(move |this, id, _, _| {
                if before.contains(&id) {
                    this.shelve_find_results();
                }
            });
            if let Some(at) = at {
                request = request.at(at);
            }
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
        // Вбудований редактор завжди, і на сервері чи в архіві теж —
        // документ на самому місці; що туди можна писати, знає документ (SPEC
        // §45.4). Дія `Edit` з `mc.ext.ini` — Alt-F4 (DR-520).
        self.open_file(crate::open::OpenRequest::edit(entry.path()), window, cx);
    }

    /// Enter і F4 на записі з позицією (CX-5.1): редактор на рядку й
    /// колонці з виводу `grep -n` чи компілятора.
    pub(crate) fn edit_at_position(&mut self, entry: &mc_panel::FileEntry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(position) = entry.position.clone() else {
            return;
        };
        let request = crate::open::OpenRequest::edit(entry.path()).at(crate::open::At::Caret(position.place()));
        self.open_file(request, window, cx);
    }

    /// Alt-F4, альтернативне редагування (B-212, DR-520): символьне посилання
    /// — правка самого посилання (`edit_symlink_cmd`, `cmd.c:1071`), бо це тип
    /// запису в каталозі, а не вмісту; решта — дія `Edit` з `mc.ext.ini`
    /// (`edit_cmd`, `cmd.c:683`) тим самим шляхом, що F3 бере View; дії нема —
    /// нічого. Каталог — теж нічого, як F4.
    pub(crate) fn edit_alternative(&mut self, _: &crate::EditAlternative, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.list(self.active).selected() else {
            return;
        };
        if matches!(entry.kind, mc_panel::EntryKind::Symlink) {
            self.edit_symlink(cx);
            return;
        }
        if entry.is_dir() || entry.is_parent {
            return;
        }
        self.edit_by_action(entry.path(), None, window, cx);
    }

    /// Дія `Edit` за типом файла; тип файла, якого ще нема, — `file` у фоні, і
    /// тоді ще раз. Поки `file` визначає тип, клавіші належать цьому Alt-F4, як
    /// F3 (FO-6.1), і друге Alt-F4 не запускає дію вдруге (R-379).
    fn edit_by_action(&mut self, path: mc_vfs::VfsPath, hold: Option<crate::open::TypeaheadHold>, window: &mut Window, cx: &mut Context<Self>) {
        let retry_path = path.clone();
        let facts = self.entry_facts(&path);
        let held = std::rc::Rc::new(std::cell::RefCell::new(hold));
        let retry_hold = held.clone();
        let state = self.file_typeahead.clone();
        let Some(found) = self.ext_action(&path, facts, mc_ext::Action::Edit, window, cx, move |this, window, cx| {
            let hold = retry_hold.borrow_mut().take();
            // Esc поки `file` визначав тип — повтору нема (OP-2.2).
            if hold.as_ref().is_some_and(crate::open::TypeaheadHold::cancelled) {
                return;
            }
            this.edit_by_action(retry_path, hold, window, cx)
        }) else {
            // Тип ще визначається: набір наперед — до відповіді.
            if held.borrow().is_none() {
                *held.borrow_mut() = Some(crate::open::TypeaheadHold::new(state));
            }
            return;
        };
        let hold = held.borrow_mut().take();
        // Дія без екрана: черга кидається; Esc скасував Alt-F4 — дії нема.
        let released = hold.is_none_or(|hold| hold.release());
        // `%f` — повний шлях, як `vfs_path_get_last_path_str` у `exec_get_file_name`.
        if let Some(value) = found
            && released
        {
            self.run_ext_value(&path, &path.display(), value, window, cx);
        }
    }

    /// Тіло редактора Zed — у сітку екрана (I-4.25, grid-twin GT-1.2):
    /// Sht-виділення бере видимий текст, а не пробіли.
    pub(crate) fn record_editor_body(&self, editor: &gpui::Entity<editor::Editor>, rows: usize, columns: usize, pitch: gpui::Pixels) -> impl IntoElement {
        let editor = editor.clone();
        mc_widget::screen::record_lines(
            move |window, cx| mc_editor::visible_lines(&editor, rows, columns, window, cx),
            pitch,
            (self.theme.panel.fg, self.theme.panel.bg),
        )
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
        if let Some(win) = self.file().and_then(crate::views::FileScreen::win) {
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
        let name = if self.file().is_some_and(|file| file.path().is_unnamed()) {
            mc_vfs::DocPlace::Unnamed.title()
        } else if self.conf.config().editor.state_full_filename {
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
        let line_height = self.metrics.line_height;
        let rows = self.file_rows(window);
        state.set_row_pixels(crate::scrolling::row_pixels(&self.metrics));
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
                    .h(line_height * rows as f32)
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
                    // Середня кнопка — PRIMARY у каретку, а не під мишу, як
                    // Sht-Ins (B-189). Фаза захоплення: Zed на
                    // натисканні ставив би каретку під мишу; свою вставку він
                    // не робить (`middle_click_paste` вимкнено).
                    .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        if event.button != gpui::MouseButton::Middle {
                            return;
                        }
                        if let Some(text) = cx.read_from_primary().and_then(|item| item.text())
                            && let Some(state) = this.active_editor_mut()
                        {
                            state.insert_text(&text, true, window, cx);
                            this.editor_observed(cx);
                        }
                        cx.stop_propagation();
                    }))
                    // Під рушієм: колесо над меню доповнення — меню.
                    .child(self.text_wheel(cx))
                    .child(state.editor.clone())
                    .child(self.record_editor_body(&state.editor, rows, columns, line_height))
                    // Протягування без Sht — виділення редактора (B-189): жест розпізнає вікно, клік
                    // — на відпусканні, протягування — блок без руху каретки (I-4.17e).
                    .child(mc_widget::screen::record_drag_select(crate::selection::SelectTarget::Editor.tag()))
                    .when(self.conf.config().editor.wrap, |el| {
                        el.child(self.wrap_hooks(state, rows, line_height, columns, window, cx))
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
                // Файла нема — порівняння скаже це саме; інший збій — не
                // «нуль байт» (CE-3.1).
                for (size, path) in sizes.iter_mut().zip(&probe) {
                    *size = mc_vfs::FoundOr::found(host.files().metadata(path, true).await)?.map_or(0, |meta| meta.size);
                }
                Ok::<_, mc_vfs::VfsError>(sizes)
            },
            move |this, sizes, cx| {
                let Some(sizes) = sizes.or_report(this, cx) else { return };
                let Some(large) = sizes.iter().position(|size| this.too_large(*size)) else {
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
        let buffers = self.open_buffers([left.clone(), right.clone()], cx);
        let work = move |host: mc_session::Session| async move {
            let paths = [left, right];
            let read = crate::diff_view::DiffState::read(host.clone(), paths.clone(), buffers, background).await?;
            let state = crate::diff_view::DiffState::new(paths, read);
            Ok::<_, String>(state)
        };
        // Переглядач різниць відкривається над екраном, з якого його
        // просили; екран тим часом закрито — порівняння вже не потрібне.
        self.call(self.screen_target(), crate::call::Call::action(), work, |this, state, _| {
            this.push_screen(Screen::Diff(Box::new(state)));
        }, cx);
    }

    /// Save (F2): запис активного екрана; файл без імені (`edit_save_cmd`) —
    /// через «Save As». Редактор файла в будь-якому режимі: «Save before
    /// close?» питають і з перегляду.
    pub(crate) fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        let screen = self.screens.active_id();
        if self.file().is_some_and(|f| f.editor().is_some() && f.path().is_unnamed()) {
            self.save_as_screen(screen, false, window, cx);
            return;
        }
        if self.file().and_then(|f| f.editor()).is_some() {
            self.save_screen(screen, false, window, cx);
            cx.notify();
        }
    }

    /// F-6.5, SH-9.1: `Ctl-o` перемикає Code layer і Shell layer. Із Code —
    /// туди, де був у Shell востаннє (зазвичай Runs); назад — туди, де був
    /// у Code.
    ///
    /// Діалог лишається на своєму боці (O-1.7, DR-549): людина йде від нього
    /// в термінал по URL чи пароль і вертається до введеного.
    pub(crate) fn shell(&mut self, _: &Shell, window: &mut Window, cx: &mut Context<Self>) {
        // Заглушка очікування — не діалог: вона тримає клавіші, поки дія не
        // скінчиться.
        if self.modals.top_is::<crate::messages::WaitDialog>() {
            return;
        }
        // Список доповнення — частина набору в Prompt: без нього він нічого не
        // значить, тож не чекає, а зникає.
        if self.modals.top_dialog().is_some_and(|dialog| dialog.types_into_prompt())
            && let Some(ticket) = self.modals.top_ticket()
        {
            self.dismiss(ticket, cx);
        }
        // Зі strip з командою — назад у Code layer, команда працює далі
        // (ST-4.3).
        if self.session.shell.input_terminal().is_some() {
            self.modals.park(crate::modals::Side::Shell);
            self.leave_terminal(window, cx);
            return;
        }
        // Клавіші Shell layer — через оболонку: фокус редактора, якого на
        // екрані вже нема, їх би не доніс.
        window.focus(&self.focus, cx);
        // На current screen на весь екран (ST-4.4): terminal команди, з якої
        // людина пішла, — теж, як у MC Ctl-o веде в subshell.
        let go = self.session.shell.return_to_current();
        self.apply_go(go, cx);
        // Жодного Shell нема — людина лишилась, де була, і діалог із нею.
        if self.session.shell.input_terminal().is_some() {
            self.modals.park(crate::modals::Side::Code);
        }
        cx.notify();
    }

    /// Діалоги боку, що на екрані, — на стек (O-1.7): показ будь-яким шляхом,
    /// тож кличе це `settle`. Shell layer, якого вже нема (жодного screen),
    /// своїх не ховає: до них було б не дійти.
    pub(crate) fn unpark_dialogs(&mut self, cx: &mut Context<Self>) {
        use crate::modals::Side;
        let in_terminal = self.session.shell.input_terminal().is_some();
        let mut returned = self.modals.unpark(if in_terminal { Side::Shell } else { Side::Code });
        if self.session.shell.last().is_none() {
            returned |= self.modals.unpark(Side::Shell);
        }
        if returned {
            cx.notify();
        }
    }

    /// F1, F3, F4 і Ctl-z із термінала, коли в Code layer чекає діалог
    /// (O-1.7): до нього, а не на інший екран під ним. `true` — повернулись.
    pub(crate) fn return_to_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let back = self.session.shell.input_terminal().is_some() && self.modals.waits_on(crate::modals::Side::Code);
        if back {
            self.leave_terminal(window, cx);
        }
        back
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
        if self.return_to_dialog(window, cx) {
            return;
        }
        let Some(index) = self.last_file_index() else {
            return;
        };
        self.leave_terminal(window, cx);
        self.switch_screen(index, window, cx);
        // Екран уже в потрібному режимі — лише він; новий запит відкриття —
        // лише щоб змінити режим екрана з пунктом сесії: вивід команди й
        // дані без файла пункту не мають, і редагувати там нема чого (§35.1,
        // §35.3, R-106).
        let wanted = if edit { crate::views::FileMode::Edit } else { crate::views::FileMode::View };
        let Some((path, mode, entry)) = self.file().map(|file| (file.path().clone(), file.mode(), file.entry())) else { return };
        if mode != wanted && entry.is_some() {
            let screen = self.screens.active_id();
            let request = if edit { crate::open::OpenRequest::edit(path) } else { crate::open::OpenRequest::view(path) };
            self.open_file(request.screen(screen), window, cx);
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// F2 в Editor (`SaveModified`): є незбережене — зберегти; інакше
    /// клавіша далі — у Shell layer (SPEC §35.2).
    pub(crate) fn save_modified(&mut self, _: &SaveModified, window: &mut Window, cx: &mut Context<Self>) {
        let writing = self.file().is_some_and(|file| {
            file.saving.as_ref().is_some_and(|version| file.editor().is_some_and(|state| state.version(cx) == *version))
        });
        // Та сама версія вже пишеться: незбережене є, другий запис не
        // потрібен, і клавіша не веде в Shell layer (shown SH-4.2, R-131).
        if writing {
            return;
        }
        if self.file().is_some_and(|file| file.modified(cx)) {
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

/// `McShell::status_row` поза оболонкою: рядок, що будується під час розкладу
/// кадру. `styles` — рядок стану й позначка незбереженого. Рядок — власний бокс
/// виділення: ліній під ним нема, а миша, що з'їхала вниз, тягла б у скопійоване
/// рядки під ним (I-4.17).
pub(crate) fn status_element(metrics: &mc_text::TextMetrics, styles: (Style, Style), line: String, modified_at: Option<usize>, columns: usize) -> AnyElement {
    use crate::panelview::text_element;
    let (bar, error) = styles;
    let Some(at) = modified_at.filter(|at| *at < columns) else {
        return div().flex_none().child(text_element(metrics, line, bar, Some(columns))).child(mc_widget::screen::record_box()).into_any_element();
    };
    let head = mc_text::cut_right(&line, at);
    let rest = line.strip_prefix(head.as_str()).unwrap_or_default();
    let mut chars = rest.chars();
    let mark = chars.next().map(String::from).unwrap_or_default();
    let tail = chars.as_str().to_string();
    div()
        .flex()
        .flex_row()
        .child(text_element(metrics, head, bar, Some(at)))
        .child(text_element(metrics, mark, error, Some(1)))
        .child(text_element(metrics, tail, bar, Some(columns - at - 1)))
        .child(mc_widget::screen::record_box())
        .into_any_element()
}

/// Кодування редактора за іменем iconv: `Ok(None)` — UTF-8, `Err` —
/// iconv такої сторінки не знає.
pub(crate) fn charset_named(name: &str) -> Result<Option<mc_editor::Charset>, String> {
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
        self.same_word_sync(cx);
        cx.notify();
    }

    pub(crate) fn with_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut mc_editor::McEditor, &mut Window, &mut Context<Self>),
    ) {
        let state = match self.file_mut() {
            Some(file) if file.mode() == crate::views::FileMode::Edit => file.editor_mut(),
            Some(file) => file.shown_view_mut().and_then(crate::views::FileView::source_mut),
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
        if !self.page_by_caret(motion, window, cx) {
            return;
        }
        self.with_editor(window, cx, |e, w, cx| e.mark_move(kind, motion, w, cx));
    }

    /// Рухи каретки, які веде вікно: сторінки (GL-5.6), краї файла й рядка (FS-4.2),
    /// Ctl-PgUp і Ctl-PgDn (`CK_TopOnScreen`, `CK_BottomOnScreen`,
    /// `mc.default.keymap:284–285`): курсор на перший чи останній рядок екрана.
    pub(crate) fn editor_move(&mut self, action: &EditorMove, window: &mut Window, cx: &mut Context<Self>) {
        let motion = action.motion;
        if matches!(motion, mc_editor::Motion::Top | mc_editor::Motion::Bottom) {
            self.trail_leave(window, cx);
        }
        // Перший етап F4: Ctl-Home і Ctl-End — на початок і кінець файла
        // через вікно, каретка — на краю (FS-4.2, R-120).
        // Краї — ціль екрана (FQ-1.4): Ctl-End спершу питає новий розмір.
        if matches!(motion, mc_editor::Motion::Top | mc_editor::Motion::Bottom) && self.first_stage_window() {
            if motion == mc_editor::Motion::Bottom {
                self.window_to_end(window, cx);
            } else {
                let id = self.active_screen();
                self.aim_screen(id, crate::open::Aim::Edge { bottom: false, size: None }, false, window, cx);
            }
            return;
        }
        // Ctl-↑ і Ctl-↓ гортають сам екран, каретка лишається в тексті.
        if let mc_editor::Motion::ScrollUp | mc_editor::Motion::ScrollDown = motion {
            let by = if motion == mc_editor::Motion::ScrollUp { -1 } else { 1 };
            self.text_shift(crate::scrolling::Shift::Rows(by, crate::scrolling::paces(cx).line), window, cx);
            return;
        }
        if !self.page_by_caret(motion, window, cx) {
            return;
        }
        self.with_editor(window, cx, |e, w, cx| e.move_plain(motion, w, cx));
        // Перший етап F4: Home і End, що дійшли до краю буфера вікна посеред
        // рядка файла, — на справжній край рядка (FO-4.2).
        if matches!(motion, mc_editor::Motion::Home | mc_editor::Motion::End) && self.first_stage_window() {
            self.window_line_edge(motion == mc_editor::Motion::Home, window, cx);
        }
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

    /// Alt-k (`CK_Bookmark`).
    pub(crate) fn editor_bookmark(&mut self, _: &EditorBookmark, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, _, cx| e.toggle_bookmark(cx));
    }

    /// Alt-o (`CK_BookmarkFlush`).
    pub(crate) fn editor_bookmark_flush(&mut self, _: &EditorBookmarkFlush, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, _, cx| e.flush_bookmarks(cx));
    }

    /// Alt-j (`CK_BookmarkNext`).
    pub(crate) fn editor_bookmark_next(&mut self, _: &EditorBookmarkNext, window: &mut Window, cx: &mut Context<Self>) {
        self.trail_leave(window, cx);
        self.with_editor(window, cx, |e, w, cx| e.bookmark_step(true, w, cx));
    }

    /// Alt-i (`CK_BookmarkPrev`).
    pub(crate) fn editor_bookmark_prev(&mut self, _: &EditorBookmarkPrev, window: &mut Window, cx: &mut Context<Self>) {
        self.trail_leave(window, cx);
        self.with_editor(window, cx, |e, w, cx| e.bookmark_step(false, w, cx));
    }

    /// Alt-[ (B-118): до відкривної дужки блоку.
    pub(crate) fn editor_block_open(&mut self, _: &EditorBlockOpen, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.block_edge(false, w, cx));
    }

    /// Alt-] (B-118): до закривної дужки блоку.
    pub(crate) fn editor_block_close(&mut self, _: &EditorBlockClose, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, w, cx| e.block_edge(true, w, cx));
    }

    /// Insert (`CK_InsertOverwrite`): вставка чи заміна.
    pub(crate) fn editor_insert_overwrite(&mut self, _: &EditorInsertOverwrite, window: &mut Window, cx: &mut Context<Self>) {
        self.with_editor(window, cx, |e, _, cx| e.toggle_overwrite(cx));
    }

    /// Alt-n: номери рядків — для всіх редакторів, як глобальна опція MC.
    pub(crate) fn editor_show_numbers(&mut self, _: &EditorShowNumbers, _w: &mut Window, cx: &mut Context<Self>) {
        self.conf_update(|config| config.editor.line_numbers = !config.editor.line_numbers, cx);
        cx.notify();
    }

    /// Ctl-w: перенос рядків — для всіх редакторів; стан — у `[editor] wrap`.
    pub(crate) fn editor_wrap(&mut self, _: &EditorWrap, _w: &mut Window, cx: &mut Context<Self>) {
        self.conf_update(|config| config.editor.wrap = !config.editor.wrap, cx);
    }

    /// Ctl-s (`edit_syntax_onoff_cmd`, `editcmd.c:846`): підсвітка — для всіх
    /// редакторів, як у MC; стан — у `[editor] syntax_highlighting`.
    pub(crate) fn editor_syntax_onoff(&mut self, _: &EditorSyntaxOnOff, _w: &mut Window, cx: &mut Context<Self>) {
        self.conf_update(|config| config.editor.syntax_highlighting = !config.editor.syntax_highlighting, cx);
    }

    /// Alt-l (`edit_goto_cmd`): «Goto line» / «Enter line:».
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
        self.trail_leave(window, cx);
        // Вікно файла: рядок шукає Opsbox (`lineOffset`, FO-4.2), а ціль поза
        // вікном — нове вікно (FO-4.5).
        if self.file().is_some_and(|file| file.win().is_some()) {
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

    /// Sht-F4 у панелі, Ctl-n у редакторі (`edit_cmd_new`): з «Ask new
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
pub(crate) fn paint_hook(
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
