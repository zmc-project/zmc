//! Навігація панеллю: курсор, вхід у каталоги й архіви, позначення,
//! швидкий пошук, сортування, фільтр, історія, закладки (§11).

use super::*;

/// Як часто дивитися, чи програма змінила копію документа (P-8.2).
const COPY_POLL: std::time::Duration = std::time::Duration::from_secs(1);

/// Вміст швидкого перегляду.
#[derive(Clone)]
pub(crate) enum QuickView {
    Lines(Vec<String>),
    Image(std::sync::Arc<gpui::Image>),
}

/// Читає для швидкого перегляду: картинку цілком, текст — першу сторінку
/// (на екран панелі більше не влізе). Файл з архіву читає сам провайдер
/// (SPEC §45.1).
async fn quick_view_read(
    host: mc_session::Session,
    path: mc_vfs::VfsPath,
    image: Option<gpui::ImageFormat>,
    rows: usize,
    columns: usize,
) -> Result<QuickView, mc_vfs::VfsError> {
    if let Some(format) = image {
        let bytes = host.files().read_all(&path).await?;
        return Ok(QuickView::Image(std::sync::Arc::new(gpui::Image::from_bytes(format, bytes))));
    }
    // Файл для перегляду — лише ради первої сторінки: кинутий, він
    // закривається (PT-6.23).
    let probe = host.viewer().open(&path).reply.await.map_err(|err| match err {
        mc_vfs::VfsError::Unsupported => mc_vfs::VfsError::Io(format!("Cannot view\n{}\nNot a regular file", path.display())),
        err => err,
    })?;
    let label = std::path::PathBuf::from(path.display());
    let mut viewer = mc_viewer::Viewer::new(label, probe.size, probe.head, probe.whole);
    viewer.set_window(rows, columns);
    Ok(QuickView::Lines(viewer.lines()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MaskKind {
    Select,
    Unselect,
    Filter,
}

/// Режим показу панелі (F-1.18, F-1.19).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PanelMode {
    Listing,
    Info,
    QuickView,
}

impl McShell {
    pub(crate) fn list(&self, side: Side) -> &FileList {
        &self.panels[side.index()].list
    }

    /// Режим панелі `side`.
    pub(crate) fn mode(&self, side: Side) -> PanelMode {
        self.panels[side.index()].mode
    }

    /// Режим панелі `side`. Хоч одна панель лишається списком, як
    /// `create_panel` MC (`layout.c:1107-1114`): не-списковий режим на бік,
    /// друга панель якого вже не список, не ставиться (R-74). `false` — не
    /// поставлено.
    pub(crate) fn set_mode(&mut self, side: Side, mode: PanelMode) -> bool {
        if mode != PanelMode::Listing && self.panels[side.other().index()].mode != PanelMode::Listing {
            return false;
        }
        self.panels[side.index()].mode = mode;
        true
    }

    /// Формати панелі `side` (TS-15).
    pub(crate) fn formats(&self, side: Side) -> &mc_config::PanelFormat {
        &self.panels[side.index()].formats
    }

    /// Швидкий пошук активного боку.
    pub(crate) fn searching(&self) -> Option<&String> {
        self.panels[self.active.index()].quick_search.as_ref()
    }

    fn search_slot(&mut self) -> &mut Option<String> {
        &mut self.panels[self.active.index()].quick_search
    }

    /// Швидкий пошук — геть з обох боків (`panel::stop_search`).
    pub(crate) fn stop_search(&mut self) -> bool {
        crate::panel::stop_search(&mut self.panels)
    }

    pub(crate) fn content(&self, side: Side) -> &crate::panel::PanelContent {
        &self.panels[side.index()].content
    }

    pub(crate) fn content_mut(&mut self, side: Side) -> &mut crate::panel::PanelContent {
        &mut self.panels[side.index()].content
    }

    /// Бік, на якому зараз стоїть вміст `id`.
    pub(crate) fn side_of(&self, id: u64) -> Option<Side> {
        [Side::Left, Side::Right].into_iter().find(|side| self.content(*side).id == id)
    }

    pub(crate) fn active_list_mut(&mut self) -> &mut FileList {
        self.list_mut(self.active)
    }

    pub(crate) fn list_mut(&mut self, side: Side) -> &mut FileList {
        &mut self.panels[side.index()].list
    }

    /// Скільки рядків списку влізло востаннє — для сторінкового руху.
    /// Скільки цілих рядків уміщує вікно (`LINES` у MC).
    pub(crate) fn screen_rows(&self, window: &Window) -> usize {
        self.rows_in(window.viewport_size())
    }

    /// Скільки цілих рядків уміщує поле `size`: вікна чи того, яким воно
    /// відкриється (`plan_window`).
    pub(crate) fn rows_in(&self, size: gpui::Size<Pixels>) -> usize {
        (size.height / self.metrics.line_height).floor() as usize
    }

    /// Рядки strip (ST-2.2): вікно бере їх у Shell layer і саме нічого не
    /// вирішує.
    pub(crate) fn strip_rows(&self, window: &Window) -> usize {
        self.session.shell.strip_rows(self.strip_room_in(window))
    }

    /// Екран Code layer над strip (ST-2.2): від нього залежать висота strip у
    /// спокої і його місткість.
    pub(crate) fn code_screen(&self) -> crate::shelllayer::CodeScreen {
        if self.panels_shown() {
            let layout = &self.conf.config().layout;
            crate::shelllayer::CodeScreen::Panels { command_prompt: layout.command_prompt, horizontal: !layout.vertical_split }
        } else {
            crate::shelllayer::CodeScreen::File
        }
    }

    /// Вікно очима strip (ST-3.5, ST-3.6), коли вікна під рукою нема (подія
    /// terminal): рядки — ті, що востаннє взяв розмір screen Shell, а він іде
    /// за вікном (`settle`). Від Prompt місткість не залежить.
    pub(crate) fn strip_room(&self) -> crate::shelllayer::Room {
        crate::shelllayer::Room::new(self.code_screen(), usize::from(self.session.shell.shells.size.1))
    }

    /// Вікно очима strip (ST-3.5, ST-3.6).
    pub(crate) fn strip_room_in(&self, window: &Window) -> crate::shelllayer::Room {
        crate::shelllayer::Room { code: self.code_screen(), rows: self.screen_rows(window), prompt: self.prompt_wants(self.window_columns(window)) }
    }

    /// Рядки екрана Code layer (ST-2.1): усі рядки вікна мінус strip.
    pub(crate) fn code_screen_height(&self, window: &Window) -> usize {
        code_screen_rows(self.screen_rows(window), self.strip_rows(window))
    }

    /// Рядки тексту Viewer, Editor, Source і Diff (ST-2.3).
    pub(crate) fn file_rows(&self, window: &Window) -> usize {
        file_text_rows(self.code_screen_height(window))
    }

    /// Рядків списку в панелі (`panel_lines`, `panel.c`).
    pub(crate) fn panel_lines(&self, side: Side, window: &Window) -> usize {
        panel_list_rows(self.panel_rect(side, window).3, self.conf.config().panel.mini_status)
    }

    /// Прямокутник панелі в знакомісцях — x, y, ширина, висота. Меню, рядка
    /// підказок і кнопок нема (PRD V-2.1, V-2.2); під панелями — strip
    /// (ST-2.3).
    pub(crate) fn panel_rect(&self, side: Side, window: &Window) -> (usize, usize, usize, usize) {
        panel_rect_for(&self.conf.config().layout, self.is_full(side), side, self.window_columns(window), self.code_screen_height(window))
    }

    /// Ширина всього вікна в знакомісцях.
    pub(crate) fn window_columns(&self, window: &Window) -> usize {
        self.columns_in(window.viewport_size())
    }

    /// Ширина поля `size` у знакомісцях.
    pub(crate) fn columns_in(&self, size: gpui::Size<Pixels>) -> usize {
        self.metrics.columns_in(size.width).max(8)
    }

    /// Ширина панелі в знакомісцях, разом із двома колонками рамки. Вікно
    /// ділиться на знакомісця, як екран термінала: ліва панель бере половину,
    /// права — решту. Залишок від ділення ширини на знакомісце лишається
    /// праворуч від правої панелі, як у термінала, а не всередині панелі:
    /// інакше горизонталь рамки виходить за вертикаль на цей залишок.
    pub(crate) fn panel_columns(&self, side: Side, window: &Window) -> usize {
        self.panel_rect(side, window).2.max(4)
    }

    /// Обидві панелі. Коли одна в `full` (Long), вона на всю ширину, і
    /// панелі лягають одна на одну: у MC вони `WOP_TOP_SELECT`, тож активна
    /// завжди нагорі, а з-під неї видно те, що вона не закриває.
    pub(crate) fn render_panels(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        // Кожна панель — на своєму прямокутнику (`setup_panels`). Коли одна
        // в `full`, вони лягають одна на одну: активна малюється останньою.
        let mut stack = div().relative().flex_1().min_h_0();
        for side in [self.active.other(), self.active] {
            let (x, y, _, rows) = self.panel_rect(side, window);
            stack = stack.child(
                div()
                    .absolute()
                    .left(self.metrics.width_of(x))
                    .top(self.metrics.line_height * y as f32)
                    .h(self.metrics.line_height * rows as f32)
                    .flex()
                    .child(self.render_panel(side, window, cx)),
            );
        }
        stack.into_any_element()
    }

    /// Панель у кілька колонок: ←/→ — її, і з набраним рядком Prompt, як
    /// `move_left` MC (`panel.c`), що рухає колонки раніше за командний
    /// рядок. Ознака господаря місця, яку питає Prompt (SL-5.10).
    pub(crate) fn panels_take_arrows(&self, window: &Window) -> bool {
        let columns = self.panel_columns(self.active, window);
        self.layout(self.active, columns).columns() > 1
    }

    pub(crate) fn move_left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        self.move_column(-1, window, cx);
    }

    pub(crate) fn move_right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        self.move_column(1, window, cx);
    }

    /// ←/→ панелі. Набраний рядок Prompt забрав клавішу раніше (SL-7.3):
    /// сюди вона доходить, лише коли Prompt від неї відмовився.
    fn move_column(&mut self, direction: isize, window: &Window, cx: &mut Context<Self>) {
        if self.panels_take_arrows(window) {
            let rows = self.panel_lines(self.active, window) as isize;
            let items = self.page_items(self.active, window);
            self.active_list_mut().move_lines(direction * rows, items);
        } else if self.conf.config().panel.navigate_with_arrows {
            // `maybe_cd`: Lynx-like motion — ліворуч `cd ..`, праворуч у
            // каталог під курсором.
            if direction < 0 {
                self.navigate(self.active, crate::panelload::Nav::Up, cx);
            } else if self.list(self.active).selected().is_some_and(|e| e.sorts_as_dir()) {
                // `S_ISDIR || link_isdir` (`panel.c:1976`): і симлінк на
                // каталог, і `..` (R-35).
                self.navigate(self.active, crate::panelload::Nav::Enter, cx);
            }
        }
        cx.notify();
    }

    /// Регістр швидкого пошуку (`qsearch_mode`): без, з, або як у
    /// сортуванні панелі.
    fn qsearch_case(&self) -> bool {
        match self.conf.config().panel.qsearch_mode {
            0 => false,
            1 => true,
            _ => self.list(self.active).sort.case_sensitive,
        }
    }

    /// Параметри кроку курсора: записів на сторінці, рядків у колонці й
    /// режим прокрутки з «Panel options».
    pub(crate) fn step_params(&self, window: &Window) -> (usize, usize, mc_panel::Scroll) {
        let scroll = mc_panel::Scroll {
            pages: self.conf.config().panel.scroll_pages,
            center: self.conf.config().panel.scroll_center,
        };
        (self.page_items(self.active, window), self.panel_lines(self.active, window), scroll)
    }

    /// Панель у форматі `full` (Long) займає весь екран.
    pub(crate) fn is_full(&self, side: Side) -> bool {
        self.conf.config().layout.vertical_split
            && self.mode(side) == PanelMode::Listing
            && self.parsed_format(side, false).full
    }

    /// Скільки записів уміщує панель: рядки на кількість груп колонок
    /// (`panel_items`, `panel.c:674`).
    pub(crate) fn page_items(&self, side: Side, window: &Window) -> usize {
        self.page_items_at(side, window, self.code_screen_height(window))
    }

    /// Скільки записів уміщує панель, коли екран Code layer має `code_rows`
    /// рядків.
    fn page_items_at(&self, side: Side, window: &Window, code_rows: usize) -> usize {
        let config = self.conf.config();
        let rect = panel_rect_for(&config.layout, self.is_full(side), side, self.window_columns(window), code_rows);
        panel_list_rows(rect.3, config.panel.mini_status) * self.layout(side, rect.2.max(4)).columns()
    }

    /// Вирівнює вікна обох списків під розмір панелей (`adjust_top_file`).
    /// Висота — та, що в strip у спокої (ST-2.3): strip, що виріс під
    /// командою чи паузою, список не зсуває, а закриває його низ, і коли
    /// strip меншає, список стоїть, де стояв. Клавіш панель у цей час не
    /// бере (ST-3.1), а її власний рух рахує видиму висоту (`page_items`).
    /// Prompt на кілька рядків — теж спокій: панель клавіші бере, тож її курсор
    /// має бути видно (DR-563).
    pub(crate) fn adjust_tops(&mut self, window: &Window) {
        let rows = self.screen_rows(window);
        let rest = self.session.shell.strip_rest_rows(self.strip_room_in(window));
        let code_rows = list_window_code_rows(rows, self.strip_rows(window), rest);
        for side in [Side::Left, Side::Right] {
            let items = self.page_items_at(side, window, code_rows);
            self.list_mut(side).adjust_top(items);
        }
    }

    /// Ширина коробки панелі — рівно ціле число знакомісць.
    pub(crate) fn panel_width(&self, side: Side, window: &Window) -> Pixels {
        self.metrics.width_of(self.panel_columns(side, window))
    }

    pub(crate) fn move_up(&mut self, _: &Up, window: &mut Window, cx: &mut Context<Self>) {
        if !self.protocol_action && self.view_scroll(crate::markdown::MarkdownScroll::Lines(-1), window, cx) {
            return;
        }
        if !self.protocol_action && self.active_text_viewer().is_some() {
            self.viewer_shift_rows(crate::scrolling::Shift::Rows(-1, crate::scrolling::paces(cx).line), cx);
            return;
        }
        let (items, lines, scroll) = self.step_params(window);
        self.active_list_mut().step(false, items, lines, scroll);
        cx.notify();
    }

    pub(crate) fn move_down(&mut self, _: &Down, window: &mut Window, cx: &mut Context<Self>) {
        if !self.protocol_action && self.view_scroll(crate::markdown::MarkdownScroll::Lines(1), window, cx) {
            return;
        }
        if !self.protocol_action && self.active_text_viewer().is_some() {
            self.viewer_shift_rows(crate::scrolling::Shift::Rows(1, crate::scrolling::paces(cx).line), cx);
            return;
        }
        let (items, lines, scroll) = self.step_params(window);
        self.active_list_mut().step(true, items, lines, scroll);
        cx.notify();
    }

    /// Переглядач: пів сторінки вниз / вгору (`d` / `u` у MC).
    pub(crate) fn half_page_down(&mut self, _: &HalfPageDown, window: &mut Window, cx: &mut Context<Self>) {
        if !self.protocol_action && self.view_scroll(crate::markdown::MarkdownScroll::Pages(0.5), window, cx) {
            return;
        }
        self.viewer_page(true, true, cx);
    }

    pub(crate) fn half_page_up(&mut self, _: &HalfPageUp, window: &mut Window, cx: &mut Context<Self>) {
        if !self.protocol_action && self.view_scroll(crate::markdown::MarkdownScroll::Pages(-0.5), window, cx) {
            return;
        }
        self.viewer_page(false, true, cx);
    }

    pub(crate) fn page_up(&mut self, _: &PageUp, window: &mut Window, cx: &mut Context<Self>) {
        if !self.protocol_action && self.view_scroll(crate::markdown::MarkdownScroll::Pages(-1.), window, cx) {
            return;
        }
        if !self.protocol_action && self.active_text_viewer().is_some() {
            self.viewer_page(false, false, cx);
            return;
        }
        let items = self.page_items(self.active, window);
        self.active_list_mut().page(false, items);
        cx.notify();
    }

    pub(crate) fn page_down(&mut self, _: &PageDown, window: &mut Window, cx: &mut Context<Self>) {
        if !self.protocol_action && self.view_scroll(crate::markdown::MarkdownScroll::Pages(1.), window, cx) {
            return;
        }
        if !self.protocol_action && self.active_text_viewer().is_some() {
            self.viewer_page(true, false, cx);
            return;
        }
        let items = self.page_items(self.active, window);
        self.active_list_mut().page(true, items);
        cx.notify();
    }

    pub(crate) fn top(&mut self, _: &Top, window: &mut Window, cx: &mut Context<Self>) {
        if !self.protocol_action {
            self.trail_leave(window, cx);
        }
        if !self.protocol_action && self.view_scroll(crate::markdown::MarkdownScroll::Top, window, cx) {
            return;
        }
        if !self.protocol_action && self.active_text_viewer().is_some() {
            self.viewer_step(|viewer| viewer.goto_offset(0), cx);
            return;
        }
        // `move_home`: і курсор, і вікно — на початок.
        self.active_list_mut().move_to(0);
        self.active_list_mut().top = 0;
        cx.notify();
    }

    pub(crate) fn bottom(&mut self, _: &Bottom, window: &mut Window, cx: &mut Context<Self>) {
        if !self.protocol_action {
            self.trail_leave(window, cx);
        }
        if !self.protocol_action && self.view_scroll(crate::markdown::MarkdownScroll::Bottom, window, cx) {
            return;
        }
        // У переглядачі — остання сторінка файлу (`mcview_moveto_bottom`).
        if !self.protocol_action && self.active_text_viewer().is_some() {
            self.viewer_to_end(cx);
            return;
        }
        let last = self.list(self.active).entries().len().saturating_sub(1);
        self.active_list_mut().move_to(last);
        cx.notify();
    }

    /// End простого переглядача: над файлом — спершу новий розмір, як
    /// `mcview_update_filesize` у `mcview_moveto_bottom` (`move.c:243-253`,
    /// R-94): лог, що росте, показується з новим кінцем, як у вигляді вікна
    /// (`window_to_end`). Уміст цілком у пам'яті — без питання.
    fn viewer_to_end(&mut self, cx: &mut Context<Self>) {
        let to_end = |this: &mut Self, cx: &mut Context<Self>| {
            this.viewer_step(
                move |viewer| {
                    viewer.to_last_page();
                    viewer.search_from_end();
                },
                cx,
            );
        };
        let whole = self.active_text_viewer().is_none_or(mc_viewer::Viewer::is_whole);
        let Some((id, origin, file, generation)) = (!whole).then(|| self.active_view_file()).flatten() else {
            to_end(self, cx);
            return;
        };
        let filter = self.file().is_some_and(|file| file.filter.is_some());
        let probe = crate::viewerlink::on_view_file(self.quiet(), origin, file, |file| file.probe());
        cx.spawn(async move |this, cx| {
            let (probe, refound) = probe.await;
            this.update(cx, |this, cx| {
                if !this.viewer_current(id, generation, refound) {
                    return;
                }
                let Some(viewer) = this.active_text_viewer_mut().filter(|viewer| viewer.id == id) else { return };
                // Вивід фільтра росте подіями команди: менший розмір файла
                // його не вкорочує.
                if let Ok(probe) = probe {
                    viewer.set_size(if filter { probe.size.max(viewer.size) } else { probe.size });
                }
                to_end(this, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn enter(&mut self, _: &Enter, _w: &mut Window, cx: &mut Context<Self>) {
        // Як у MC: непорожній командний рядок забирає Enter собі.
        if !self.prompt.line().value().trim().is_empty() {
            self.command_run(&CommandRun, _w, cx);
            return;
        }
        self.enter_entry(_w, cx);
    }

    /// Подвійний клік (I-11.13): дія над записом під курсором; набране в
    /// командному рядку не виконується (codeReview261006 #6).
    pub(crate) fn panel_enter_entry(&mut self, _: &PanelEnterEntry, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_entry(window, cx);
    }

    /// `do_enter`: увійти, відкрити, виконати запис під курсором.
    fn enter_entry(&mut self, _w: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.list(self.active).selected().cloned() else {
            return;
        };
        // Каталог або симлінк на каталог (`link_isdir`, `panel.c:2870`).
        if entry.sorts_as_dir() {
            self.navigate(self.active, crate::panelload::Nav::Enter, cx);
            cx.notify();
            return;
        }
        // CX-5.1: рядок `файл:рядок:текст` — редактор на цій позиції.
        if entry.position.is_some() {
            self.edit_at_position(&entry, _w, cx);
            return;
        }
        // F-11.2: Enter на архіві відкриває його як каталог — де б архів не
        // лежав: на диску, на сервері, в іншому архіві.
        if mc_vfs::is_archive(std::path::Path::new(&entry.name)) {
            self.open_archive(entry.path(), cx);
            return;
        }
        // MD-1.1: Enter на `.md` — документ як каталог розділів; розділ
        // усередині документа — файл, вглиб він не заходить (MD-2.3).
        if entry.name.as_encoded_bytes().ends_with(b".md") && !matches!(self.list(self.active).cwd, mc_vfs::VfsPath::Markdown { .. }) {
            self.open_md_document(entry.path(), cx);
            return;
        }
        // B-001: Enter — «відкрити», як у віконних файлових менеджерах, а не
        // дія Open з `mc.ext.ini`. Файл з архіву чи сервера — програмою через
        // тимчасову копію (I-21.16); виконуваний звідти не запускається.
        // Виконуваний файл табору запускається там само, окремим Run;
        // звичайний відкривається програмою машини Pult напряму, лише коли
        // файл хоста — файл машини Pult (EN-6.3), інакше — через копію (P-8.2).
        let local = match entry.local_path() {
            Some(path) if entry.is_executable() => Some(path),
            _ => self.camp.camp_as_pult(&entry.path()).map(|pult| pult.fs_path().to_path_buf()),
        };
        let Some(path) = local else {
            if !entry.is_executable() {
                let path = entry.path();
                // Великий файл із сервера чи хоста качається цілком — спершу
                // питання.
                if !matches!(path, mc_vfs::VfsPath::Archive { .. }) && self.too_large(entry.size) {
                    self.modals.show(crate::query::QueryDialog::new("Open", format!(
                            "File \"{}\" is {} MB.\nDownload it to open?",
                            entry.display_name(),
                            entry.size / (1024 * 1024)
                        ), &["&Yes", "&No"], 1, false, {
                        let path = Box::new(path);
                        move |this, answer, _, cx| {
                            if answer == Some(0) { this.open_remote(*path, cx); }
                        }
                    }).boxed());
                    cx.notify();
                    return;
                }
                // Файл з архіву назад не повертається — людина знає це
                // заздалегідь (PRD pult-opsbox §14, I-21.17).
                if !mc_vfs::caps(&path).write {
                    self.modals.show(crate::query::QueryDialog::new("Open", format!(
                            "File \"{}\" is inside an archive.\nChanges to it will not be saved.\nOpen it?",
                            entry.display_name()
                        ), &["&Yes", "&No"], 0, false, {
                        let path = Box::new(path);
                        move |this, answer, _, cx| {
                            if answer == Some(0) { this.open_remote(*path, cx); }
                        }
                    }).boxed());
                    cx.notify();
                    return;
                }
                self.open_remote(path, cx);
            }
            return;
        };
        if entry.is_executable() {
            // `./ім'я`, як `do_enter_on_file_entry` (`panel.c:2916`): Run
            // стартує в каталозі панелі (SH-14.1). Файл з іншого каталогу
            // (панелізований список) — повним шляхом. Ім'я — `name_quote`, як
            // у MC: без лапок (B-085), з байтів (PF-3.2).
            let here = self.list(self.active).cwd.as_local().is_some_and(|cwd| path.parent() == Some(cwd));
            let command = match path.file_name() {
                Some(name) if here => format!("./{}", mc_paths::shell::name_quote(name.as_encoded_bytes())),
                _ => mc_paths::shell::name_quote(path.as_os_str().as_encoded_bytes()),
            };
            if self.conf.config().confirm.execute {
                self.modals.show(crate::query::QueryDialog::new("mc", "Do you really want to execute?".into(), &["&Yes", "&No"], 0, false, move |this, answer, _, cx| {
                    if answer == Some(0) { this.run_here(command, mc_session::run::Origin::EnterOnFile, crate::shelllayer::Back::Code(crate::shelllayer::CodeAt::Panels), cx); }
                }).boxed());
                cx.notify();
                return;
            }
            self.run_here(command, mc_session::run::Origin::EnterOnFile, crate::shelllayer::Back::Code(crate::shelllayer::CodeAt::Panels), cx);
            return;
        }
        // Документ — програмою, яку система пов'язує з його типом; нема
        // програми — нічого. Система відповідає не миттєво — у фоні.
        cx.background_executor()
            .spawn(async move {
                mc_ext::open::open(&path);
            })
            .detach();
    }

    /// Файл з архіву чи сервера — програмою машини Pult через копію на
    /// ній (P-8.2, I-21.16, EN-4.4): уміст — потоком з Opsbox, копія — у
    /// каталозі 0700, і тримає її вікно. Змінену копію записуваного місця
    /// Pult помічає й пише на місце через сесію, де копію створено; файл з
    /// архіву назад не повертається. Не вдалося скопіювати — повідомлення, а
    /// не тиша.
    pub(crate) fn open_remote(&mut self, path: mc_vfs::VfsPath, cx: &mut Context<Self>) {
        let place = path.clone();
        let work = move |session: mc_session::Session| async move {
            // Право на зворотний запис — у хоста, а не на диску Pult (OP-5.5).
            let writable = session.files().writable(&place);
            // Уміст — потоком просто у файл копії, не в пам'ять вікна; вузол
            // місця — до читання: змінене відтоді місце назад без питання не
            // переписується (EN-4.4a).
            let name = place.file_name().unwrap_or_else(|| "file".into());
            let copy = mc_session::PultCopy::download(&name, place.clone(), &session).await?;
            Ok::<_, mc_vfs::VfsError>((std::rc::Rc::new(copy), writable))
        };
        self.call_result(self.link_target(), crate::call::Call::action(), work, move |this, copied, cx| {
            let copied = copied.or(|err| {
                this.modals.message("Open", format!("Cannot open file\n{}\n{err}", path.display()));
                crate::call::Handled::Shown
            });
            if let Some((copy, writable)) = copied {
                this.open_desktop_copy(copy, writable, cx);
            }
        }, cx);
    }

    /// Копія файла — програмі машини Pult; змінена — назад на місце, поки жива
    /// сесія, де копію створено, і місце записуване.
    fn open_desktop_copy(&mut self, copy: std::rc::Rc<mc_session::PultCopy>, writable: impl std::future::Future<Output = mc_vfs::Writable> + 'static, cx: &mut Context<Self>) {
        // Файл тримає вікно: переїзд табору чи нова сесія його не
        // видаляють (програма його ще показує).
        let desktop = std::rc::Rc::new(DesktopCopy::new(copy.clone()));
        self.desktop_copies.push(desktop.clone());
        let opened = copy.path().fs_path().to_path_buf();
        let opening = cx.background_spawn(async move { mc_ext::open::open(&opened) });
        let task = cx.spawn(async move |this, cx| {
            // Програми нема — копію нікому тримати: геть разом з опитуванням,
            // а не до кінця вікна (R-84).
            if !opening.await {
                this.update(cx, |this, _| this.desktop_copies.retain(|held| !std::rc::Rc::ptr_eq(held, &desktop))).ok();
                return;
            }
            if writable.await == mc_vfs::Writable::No {
                return;
            }
            desktop.writable.set(true);
            // Змінена копія — на місце, поки жива сесія, де її створено.
            let file = copy.path().fs_path().to_path_buf();
            let mut seen = desktop.written.get();
            loop {
                cx.background_executor().timer(COPY_POLL).await;
                let now = modified(&file);
                if now.is_none() {
                    return;
                }
                if now == seen {
                    continue;
                }
                let before = std::mem::replace(&mut seen, now);
                // Той самий запис у місце, що й Save (OP-1.8); сесія відмовляє
                // писати копію іншої сесії (EN-4.4).
                let mut result = match desktop.write(&this, false, cx).await {
                    Err(()) => return,
                    Ok(None) => continue,
                    Ok(Some(result)) => result,
                };
                // Сесії тимчасово нема (обрив, переприв'язка) — це не відмова
                // місця: зміна чекає зв'язку й іде наступним опитуванням (EN-4.4a,
                // R-187).
                if matches!(&result, Err(mc_vfs::VfsError::Io(text)) if text == crate::link::NOT_READY) {
                    seen = before;
                    continue;
                }
                // Місце змінили чи прибрали, відколи його прочитано, або
                // вузол копії мертвий після переприв'язки — звірити нема з
                // чим: переписати — лише за згодою людини, інакше копію
                // лишено їй (EN-4.4a).
                if matches!(result, Err(mc_vfs::VfsError::Changed(_) | mc_vfs::VfsError::Lost(_) | mc_vfs::VfsError::NotFound)) {
                    let (answer, answered) = futures::channel::oneshot::channel();
                    let place = copy.place().display();
                    let asked = this.update(cx, |this, cx| {
                        this.modals.show(crate::query::QueryDialog::new("Warning", format!("The file\n{place}\nhas been modified in the meantime. Overwrite it?"), &["&Yes", "&No"], 1, false, move |_, answer_index, _, _| {
                            let _ = answer.send(answer_index == Some(0));
                        }).boxed());
                        cx.notify();
                    });
                    if asked.is_err() {
                        return;
                    }
                    if !answered.await.unwrap_or(false) {
                        copy.keep();
                        continue;
                    }
                    result = match desktop.write(&this, true, cx).await {
                        Err(()) => return,
                        Ok(None) => continue,
                        Ok(Some(result)) => result,
                    };
                }
                if let Err(err) = result {
                    let alive = this.update(cx, |this, cx| {
                        this.modals.message("Save", format!("Cannot write file\n{}\n{err}\nThe edited copy is kept in\n{}", copy.place().display(), file.display()));
                        copy.keep();
                        cx.notify();
                    });
                    if alive.is_err() {
                        return;
                    }
                }
            }
        });
        // Цикл повернення — стану сесії: скидання сесії його зупиняє (OP-5.5).
        self.session.copy_loops.push(task);
    }

    /// Вихід чи переїзд (I-21.16, EN-4.4a): змінені копії робочого столу,
    /// ще не записані на місце, — на місце, після записів, що вже йдуть.
    /// Копії, лишені людині раніше (про них уже сказано), не пишуться: інакше
    /// мертвий сервер не дав би вийти. Невдалі — лишено людині; повертає
    /// текст про них для повідомлення, `None` — усе на місці.
    pub(crate) fn flush_desktop_copies(&self, cx: &mut Context<Self>) -> impl std::future::Future<Output = Option<String>> + 'static + use<> {
        // Копії старої сесії (після переїзду) писати нікуди: інша сесія їх
        // не пише (EN-4.4a). Змінена — лишається людині без спроби запису,
        // а не скасовує вихід помилкою (quit-debts QD-2.2, R-132).
        let session = self.quiet();
        let mine = |desktop: &&std::rc::Rc<DesktopCopy>| session.as_ref().is_some_and(|session| desktop.copy.belongs_to(session));
        for desktop in self.desktop_copies.iter().filter(|desktop| desktop.writable.get() && !mine(desktop)) {
            desktop.keep_if_changed();
        }
        let copies: Vec<_> = self.desktop_copies.iter().filter(|desktop| desktop.writable.get() && mine(desktop)).cloned().collect();
        let this = cx.weak_entity();
        let mut cx = cx.to_async();
        async move {
            let mut failed = Vec::new();
            for desktop in copies {
                if desktop.copy.kept() {
                    continue;
                }
                let result = match desktop.write_changed(&this, &mut cx).await {
                    Err(()) => return None,
                    Ok(result) => result,
                };
                if let Err(err) = result {
                    desktop.copy.keep();
                    failed.push(format!("Cannot write file\n{}\n{err}\nThe edited copy is kept in\n{}", desktop.copy.place().display(), desktop.copy.path().fs_path().display()));
                }
            }
            (!failed.is_empty()).then(|| failed.join("\n\n"))
        }
    }
}

/// Копія для програми робочого столу у вікні (EN-4.4a): що з неї вже на
/// місці, і замок запису — вихід чекає запису, що йде.
pub(crate) struct DesktopCopy {
    pub(crate) copy: std::rc::Rc<mc_session::PultCopy>,
    /// Місце записуване — хост відповів «так»; до того вихід копію не пише.
    writable: std::cell::Cell<bool>,
    /// Час зміни копії, чий уміст уже на місці (чи з яким копію створено).
    written: std::cell::Cell<Option<std::time::SystemTime>>,
    /// Записи копії — по черзі (I-21.16).
    lock: futures::lock::Mutex<()>,
}

/// Час зміни локального файла.
fn modified(file: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(file).and_then(|meta| meta.modified()).ok()
}

impl DesktopCopy {
    fn new(copy: std::rc::Rc<mc_session::PultCopy>) -> Self {
        let written = modified(copy.path().fs_path());
        Self { copy, writable: std::cell::Cell::new(false), written: std::cell::Cell::new(written), lock: futures::lock::Mutex::new(()) }
    }

    /// Поточний уміст копії — на місце, після запису, що вже йде. `None` —
    /// копію не прочитати; `Err` — вікна вже нема.
    async fn write(&self, this: &gpui::WeakEntity<McShell>, force: bool, cx: &mut gpui::AsyncApp) -> Result<Option<mc_vfs::VfsResult<()>>, ()> {
        let _turn = self.lock.lock().await;
        self.write_locked(this, force, cx).await
    }

    /// Копія змінилась відтоді, як її вміст востаннє дійшов на місце, — на
    /// місце; ні — нічого. Копію не прочитати — помилка.
    async fn write_changed(&self, this: &gpui::WeakEntity<McShell>, cx: &mut gpui::AsyncApp) -> Result<mc_vfs::VfsResult<()>, ()> {
        let _turn = self.lock.lock().await;
        let file = self.copy.path().fs_path();
        if modified(file) == self.written.get() {
            return Ok(Ok(()));
        }
        Ok(self.write_locked(this, false, cx).await?.unwrap_or_else(|| Err(mc_vfs::VfsError::Io(format!("Cannot read {}", file.display())))))
    }

    /// Копія змінилась відтоді, як її вміст востаннє дійшов на місце, — лишити
    /// людині: прибирання кореня її не видалить.
    pub(crate) fn keep_if_changed(&self) {
        if modified(self.copy.path().fs_path()) != self.written.get() {
            self.copy.keep();
        }
    }

    async fn write_locked(&self, this: &gpui::WeakEntity<McShell>, force: bool, cx: &mut gpui::AsyncApp) -> Result<Option<mc_vfs::VfsResult<()>>, ()> {
        let file = self.copy.path().fs_path();
        let now = modified(file);
        let Ok(bytes) = std::fs::read(file) else { return Ok(None) };
        let result = put_back(this, &self.copy, bytes, force, cx).await?;
        if result.is_ok() {
            self.written.set(now);
        }
        Ok(Some(result))
    }
}

/// Копію робочого столу — на місце через сесію вікна (EN-4.4a); сесії нема —
/// «не готово». `Err` — вікна вже нема.
async fn put_back(this: &gpui::WeakEntity<McShell>, copy: &std::rc::Rc<mc_session::PultCopy>, bytes: Vec<u8>, force: bool, cx: &mut gpui::AsyncApp) -> Result<Result<(), mc_vfs::VfsError>, ()> {
    let upload = this.update(cx, |this, _| this.quiet().map(|session| session.put_back(copy, bytes, force))).map_err(|_| ())?;
    Ok(match upload {
        Some(upload) => upload.await,
        None => Err(mc_vfs::VfsError::Io(crate::link::NOT_READY.into())),
    })
}

impl McShell {
    /// Архів як каталог (F-11.2): шлях VFS, індекс читає провайдер і кешує.
    pub(crate) fn open_archive(&mut self, file: mc_vfs::VfsPath, cx: &mut Context<Self>) {
        let target = mc_vfs::VfsPath::Archive {
            file: Box::new(file),
            inner: String::new(),
        };
        self.navigate(self.active, crate::panelload::Nav::Load(target), cx);
    }

    /// Документ Markdown як каталог розділів (MD-1.1): індекс будує й
    /// кешує провайдер.
    pub(crate) fn open_md_document(&mut self, file: mc_vfs::VfsPath, cx: &mut Context<Self>) {
        let target = mc_vfs::VfsPath::Markdown {
            file: Box::new(file),
            inner: String::new(),
        };
        self.navigate(self.active, crate::panelload::Nav::Load(target), cx);
    }

    /// Ctl-PgUp (`goto_parent_dir`, `panel.c:2266–2302`): у панелізованому
    /// списку — у каталог запису під курсором, курсор на сам файл (R-31);
    /// інакше — у батьківський каталог.
    pub(crate) fn cd_parent(&mut self, _: &CdParent, _w: &mut Window, cx: &mut Context<Self>) {
        let list = self.list(self.active);
        // `..` панелізованого списку — корінь панелізації, як `goto_parent_dir`,
        // а не рівень над ним (R-209).
        if list.panelized && list.selected().is_some_and(|entry| entry.is_parent) {
            let root = list.cwd.clone();
            self.navigate(self.active, crate::panelload::Nav::Load(root), cx);
            cx.notify();
            return;
        }
        let found = list.panelized.then(|| list.selected().filter(|entry| !entry.is_parent).map(|entry| entry.path())).flatten();
        if let Some(path) = found
            && let Some(dir) = path.parent()
        {
            self.load_and_select(self.active, dir, path.file_name(), cx);
        } else {
            self.navigate(self.active, crate::panelload::Nav::Up, cx);
        }
        cx.notify();
    }

    pub(crate) fn change_panel(&mut self, _: &ChangePanel, _w: &mut Window, cx: &mut Context<Self>) {
        // Info і Quick view фокуса не беруть (`info.c:375`, I-10.13,
        // codeReview261006 #32).
        if self.mode(self.active.other()) != PanelMode::Listing {
            return;
        }
        self.set_active(self.active.other(), cx);
        cx.notify();
    }

    /// Активна панель — `side`, хоч би як її вибрали (Tab, миша, меню, Info
    /// на іншій): інша панель — інший current dir (SL-9.1, SL-9.2), бекенд
    /// Prompt іде за ним, а швидкий пошук закінчується (R-60).
    pub(crate) fn set_active(&mut self, side: Side, cx: &mut Context<Self>) {
        if self.active == side {
            return;
        }
        self.active = side;
        self.stop_search();
        self.sync_shell_dir(cx);
    }

    /// `mark_file`: позначення, далі вниз, якщо ввімкнено `mark_moves_down`.
    pub(crate) fn mark(&mut self, _: &Mark, window: &mut Window, cx: &mut Context<Self>) {
        let down = self.conf.config().panel.mark_moves_down;
        self.mark_and_move(down.then_some(true), window, cx);
    }

    /// `mark_file_up` / `mark_file_down`: позначення й крок у заданий бік.
    pub(crate) fn mark_up(&mut self, _: &MarkUp, window: &mut Window, cx: &mut Context<Self>) {
        self.paint_and_move(false, window, cx);
    }

    pub(crate) fn mark_down(&mut self, _: &MarkDown, window: &mut Window, cx: &mut Context<Self>) {
        self.paint_and_move(true, window, cx);
    }

    /// Sht-↑↓ — «фарба»: перший файл мазка вирішує, позначати чи знімати,
    /// і далі те саме з кожним наступним, а не перемикання кожного (як у MC).
    /// Мазок — поки тримається Sht.
    fn paint_and_move(&mut self, down: bool, window: &Window, cx: &mut Context<Self>) {
        let list = self.list(self.active);
        let first = !list.is_marked(list.cursor);
        let paint = *self.paint.get_or_insert(first);
        self.active_list_mut().set_mark(paint);
        let (items, lines, scroll) = self.step_params(window);
        self.active_list_mut().step(down, items, lines, scroll);
        cx.notify();
    }

    fn mark_and_move(&mut self, step: Option<bool>, window: &Window, cx: &mut Context<Self>) {
        self.active_list_mut().toggle_mark();
        if let Some(down) = step {
            let (items, lines, scroll) = self.step_params(window);
            self.active_list_mut().step(down, items, lines, scroll);
        }
        cx.notify();
    }

    /// `toggle_panels_split`, `panels_split_equal`, `panels_split_more` /
    /// `_less` (`layout.c`): поділ панелей з клавіатури.
    pub(crate) fn split_vert_horiz(&mut self, _: &SplitVertHoriz, _w: &mut Window, cx: &mut Context<Self>) {
        self.conf_update(|config| config.layout.vertical_split = !config.layout.vertical_split, cx);
    }

    pub(crate) fn panels_split(&mut self, delta: isize, window: &Window, cx: &mut Context<Self>) {
        let (_, _, cols, rows) = self.panel_rect(Side::Left, window);
        self.conf_update(|config| {
            let l = &mut config.layout;
            match (l.vertical_split, delta) {
                (true, 0) => l.vertical_equal = true,
                (false, 0) => l.horizontal_equal = true,
                (true, _) => {
                    l.vertical_equal = false;
                    l.left_panel_size = cols.saturating_add_signed(delta);
                }
                (false, _) => {
                    l.horizontal_equal = false;
                    l.top_panel_size = rows.saturating_add_signed(delta);
                }
            }
        }, cx);
    }

    /// `toggle_show_hidden` (`filemanager.c:1063`): прапорець один на обидві
    /// панелі і запам'ятовується між сеансами — у MC через `auto_save_setup`,
    /// тут одразу записом у конфіг.
    pub(crate) fn show_hidden(&mut self, _: &ShowHidden, _w: &mut Window, cx: &mut Context<Self>) {
        self.conf_update(|config| config.panel.show_hidden = !config.panel.show_hidden, cx);
    }

    pub(crate) fn search(&mut self, _: &Search, _w: &mut Window, cx: &mut Context<Self>) {
        match self.searching().cloned() {
            None => *self.search_slot() = Some(String::new()),
            // Повторне натискання — наступний збіг (F-2.5); з порожнім
            // зразком — попередній, як `start_search` (`panel.c:2811`).
            Some(mut pattern) => {
                if pattern.is_empty() {
                    let Some(prev) = self.panels[self.active.index()].prev_search.clone() else {
                        return;
                    };
                    *self.search_slot() = Some(prev.clone());
                    pattern = prev;
                }
                let case = self.qsearch_case();
                let list = self.list(self.active);
                let from = list.cursor + 1;
                if let Some(index) = list.find_next(&pattern, from, case) {
                    self.active_list_mut().move_to(index);
                }
            }
        }
        cx.notify();
    }

    /// Команда з клавіші, крім самого пошуку, закінчує швидкий пошук, як
    /// `stop_search` у `panel_execute_cmd` MC (`panel.c:3533`). Команда
    /// перехоплює клавішу раніше за `quick_search_key`, тож стежимо після неї.
    pub(crate) fn stop_search_on_commands(&mut self, cx: &mut Context<Self>) {
        let subscription = cx.observe_keystrokes(|shell, event, _, cx| {
            let Some(action) = event.action.as_ref() else {
                return;
            };
            if !action.as_any().is::<Search>() && shell.stop_search() {
                cx.notify();
            }
        });
        self.search_stopper = Some(subscription);
    }

    /// Знак у швидкий пошук і пошук; знак, після якого збігу нема, з
    /// буфера прибирається (`do_search`, `panel.c:2793`).
    fn quick_search_push(&mut self, ch: char) {
        let Some(buffer) = self.search_slot().as_mut() else {
            return;
        };
        buffer.push(ch);
        let pattern = buffer.clone();
        let from = self.list(self.active).cursor;
        let case = self.qsearch_case();
        match self.list(self.active).find_next(&pattern, from, case) {
            Some(index) => self.active_list_mut().move_to(index),
            None => {
                if let Some(buffer) = self.search_slot().as_mut() {
                    buffer.pop();
                }
            }
        }
    }

    pub(crate) fn quick_search_key(&mut self, keystroke: &gpui::Keystroke) -> bool {
        let Some(buffer) = self.search_slot().as_mut() else {
            return false;
        };
        match keystroke.key.as_str() {
            "escape" => {
                self.stop_search();
                return true;
            }
            "backspace" => {
                buffer.pop();
            }
            _ => {
                let plain = !keystroke.modifiers.control
                    && !keystroke.modifiers.alt
                    && !keystroke.modifiers.platform;
                let Some(ch) = keystroke
                    .key_char
                    .as_deref()
                    .filter(|c| plain && c.chars().count() == 1)
                    .filter(|c| !c.chars().next().unwrap().is_control())
                else {
                    // Будь-яка інша клавіша виходить з режиму і обробляється
                    // звичайним чином (I-11.9).
                    self.stop_search();
                    return false;
                };
                let ch = ch.chars().next().unwrap_or_default();
                self.quick_search_push(ch);
                return true;
            }
        }
        // Backspace: пошук за коротшим буфером.
        let pattern = self.searching().cloned().unwrap_or_default();
        let from = self.list(self.active).cursor;
        let case = self.qsearch_case();
        if let Some(index) = self.list(self.active).find_next(&pattern, from, case) {
            self.active_list_mut().move_to(index);
        }
        true
    }

    pub(crate) fn select(&mut self, _: &Select, _w: &mut Window, cx: &mut Context<Self>) {
        self.open_mask(MaskKind::Select, self.active, cx);
    }

    pub(crate) fn unselect(&mut self, _: &Unselect, _w: &mut Window, cx: &mut Context<Self>) {
        self.open_mask(MaskKind::Unselect, self.active, cx);
    }

    pub(crate) fn filter(&mut self, action: &Filter, _w: &mut Window, cx: &mut Context<Self>) {
        let side = action.side.unwrap_or(self.active);
        self.open_mask(MaskKind::Filter, side, cx);
    }

    /// `panel_select_unselect_files_dialog`: поле з останнім значенням
    /// (`INPUT_LAST_TEXT`) і прапорці — спільні для виділення
    /// (`panels_options.select_flags`) і власні у фільтра панелі.
    /// `side` — панель фільтра; виділення — завжди активна.
    pub(crate) fn open_mask(&mut self, kind: MaskKind, side: Side, cx: &mut Context<Self>) {
        let side = if kind == MaskKind::Filter { side } else { self.active };
        let flags = match kind {
            MaskKind::Filter => self
                .list(side)
                .filter
                .as_ref()
                .map_or(self.filter_flags, |mask| mask.flags),
            _ => self.select_flags,
        };
        self.show_dialog(crate::field_dialogs::MaskDialog {
            kind,
            side,
            input: self.history_input(
                self.last_mask[kind as usize].clone(),
                40,
                match kind {
                    MaskKind::Select => ":select_cmd: Select ",
                    MaskKind::Unselect => ":select_cmd: Unselect ",
                    MaskKind::Filter => "mc.fm.panel-filter",
                },
            ),
            flags,
        });
        cx.notify();
    }

    pub(crate) fn select_invert(&mut self, _: &SelectInvert, _w: &mut Window, cx: &mut Context<Self>) {
        let files_only = self.conf.config().panel.reverse_files_only;
        self.active_list_mut().invert_marks(files_only);
        cx.notify();
    }

    pub(crate) fn cycle_format(&mut self, _: &CycleListingFormat, _w: &mut Window, cx: &mut Context<Self>) {
        let next = self.list(self.active).format.next();
        self.active_list_mut().set_format(next);
        cx.notify();
    }

    pub(crate) fn sort_by_name(&mut self, _: &SortByName, _w: &mut Window, cx: &mut Context<Self>) {
        self.active_list_mut().set_sort_field_key(mc_panel::SortField::Name);
        cx.notify();
    }

    pub(crate) fn sort_by_ext(&mut self, _: &SortByExt, _w: &mut Window, cx: &mut Context<Self>) {
        self.active_list_mut()
            .set_sort_field_key(mc_panel::SortField::Extension);
        cx.notify();
    }

    pub(crate) fn sort_by_size(&mut self, _: &SortBySize, _w: &mut Window, cx: &mut Context<Self>) {
        self.active_list_mut().set_sort_field_key(mc_panel::SortField::Size);
        cx.notify();
    }

    pub(crate) fn sort_by_mtime(&mut self, _: &SortByMTime, _w: &mut Window, cx: &mut Context<Self>) {
        self.active_list_mut()
            .set_sort_field_key(mc_panel::SortField::MTime);
        cx.notify();
    }

    pub(crate) fn reread(&mut self, _: &Reread, _w: &mut Window, cx: &mut Context<Self>) {
        // `UP_RELOAD` знімає панелізацію — лише з поточної (`cmd.c:793`,
        // `UP_ONLY_CURRENT`): знахідки на іншій панелі лишаються.
        self.active_list_mut().panelized = false;
        // Лише поточна панель, а сусідня — коли показує той самий каталог,
        // як `reread_cmd` (R-292).
        self.reload_panel(self.active, cx);
        if self.list(self.active.other()).cwd == self.list(self.active).cwd {
            self.reload_panel(self.active.other(), cx);
        }
    }

    pub(crate) fn swap(&mut self, _: &Swap, _w: &mut Window, cx: &mut Context<Self>) {
        // `swap_panels` (`layout.c:1251`): дві панелі списком міняються
        // вмістом, а режим, сортування, формат, фільтр і історія лишаються на
        // боці; з `simple_swap` чи коли одна з них Info / Quick view —
        // міняються цілком (EN-13.1). Задачі вмісту — переходи, стеження,
        // курсор після завантаження — їдуть разом із ним.
        let both_listing = self.panels.iter().all(|panel| panel.mode == PanelMode::Listing);
        let whole = self.conf.config().panel.simple_swap || !both_listing;
        crate::panel::swap(&mut self.panels, whole);
        if whole {
            // Формати — поля боку (TS-15): поїхали з ним; конфіг — запис
            // (`conf_update` бере їх із боків сам).
            self.conf_update(|_| {}, cx);
        }
        // Активним лишається той самий каталог, а не той самий бік
        // (`layout.c:1287`, codeReview261006 #33). Швидкий пошук — бокові:
        // на Ctl-u він закінчується.
        self.active = self.active.other();
        self.stop_search();
        cx.notify();
    }

    /// F-2.17: рахує у фоні, щоб панель на 100k записів не вішала вікно.
    /// Ctl-Space (`smart_dirsize_cmd`, `cmd.c:1207–1263`, R-32): на `..` чи
    /// з позначеними каталогами — усі каталоги панелі (позначені, коли є);
    /// інакше — каталог під курсором, і з `mark_moves_down` — крок униз.
    pub(crate) fn dir_size(&mut self, _: &DirSize, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.list(self.active);
        let dirs_marked = list.marked.iter().filter_map(|i| list.entries().get(*i)).any(|e| e.is_dir() && !e.is_parent);
        let on_parent = list.selected().is_some_and(|e| e.is_parent);
        let targets: Vec<mc_vfs::VfsPath> = if on_parent || dirs_marked {
            list.entries()
                .iter()
                .enumerate()
                .filter(|(i, e)| e.is_dir() && !e.is_parent && (!dirs_marked || list.marked.contains(i)))
                .map(|(_, e)| e.path())
                .collect()
        } else {
            let single = list.selected().filter(|e| e.is_dir() && !e.is_parent).map(|e| vec![e.path()]).unwrap_or_default();
            if self.conf.config().panel.mark_moves_down {
                let (items, lines, scroll) = self.step_params(window);
                self.active_list_mut().step(true, items, lines, scroll);
            }
            single
        };
        if targets.is_empty() {
            cx.notify();
            return;
        }
        // Рахунок уже йде: другий поруч не стартує (R-67). Рахунок — задача,
        // яку тримає його заглушка: знята заглушка (Esc, зміна сесії) кидає
        // і задачу, тож «рахунок іде» — це «заглушка відкрита» (R-80).
        if self.session.dir_sizing.is_some_and(|ticket| self.modals.is_open(ticket)) {
            return;
        }
        let Some(session) = self.quiet() else {
            self.no_session(cx);
            return;
        };
        // Задача з блоком «Directory scanning» і Abort, як `smart_dirsize_cmd`
        // MC (`cmd.c:1236`, I-11.12): Esc кінчає рахунок, а пораховане вже лишається
        // в панелі.
        let scanning = |path: &mc_vfs::VfsPath| format!("Directory scanning: {}", path.display());
        let notice = self.wait_notice(targets.first().map(scanning).unwrap_or_default(), cx);
        // Блок каже, який каталог рахується зараз (R-75); лічильника всередині
        // дерева нема — розмір приходить однією сумою (§26.1).
        let title = notice.title();
        let ticket = self.modals.wait_cancel(notice, Box::new(|_, cx| cx.notify()));
        self.session.dir_sizing = Some(ticket);
        // Розміри — тій самій панелі; пішла в інший каталог — рахувати далі
        // нема для кого. Перечитування того самого каталогу не заважає:
        // розмір шукає свій запис за шляхом. Кожен розмір — у панель, щойно
        // пораховано.
        let panel = self.panel_in_target(self.active);
        let work = cx.spawn(async move |this, cx| {
            for path in targets {
                title.set(scanning(&path));
                let size = session.files().dir_size(&path).await.unwrap_or(0);
                let further = this
                    .update(cx, |this, cx| {
                        let side = this.target_side(&panel)?;
                        this.list_mut(side).set_dir_size(&path, size);
                        cx.notify();
                        Some(())
                    })
                    .ok()
                    .flatten();
                if further.is_none() {
                    break;
                }
            }
            this.update(cx, |this, cx| {
                // Задача дійшла до кінця: заглушка її відпускає, щоб зняття
                // не кинуло задачу, що саме виконується.
                this.modals.release_work(ticket);
                this.dismiss(ticket, cx);
                cx.notify();
            })
            .ok();
        });
        self.modals.hold_work(ticket, work);
    }

    pub(crate) fn history_prev(&mut self, _: &HistoryPrev, _w: &mut Window, cx: &mut Context<Self>) {
        self.navigate(self.active, crate::panelload::Nav::HistoryBack, cx);
        cx.notify();
    }

    pub(crate) fn history_next(&mut self, _: &HistoryNext, _w: &mut Window, cx: &mut Context<Self>) {
        self.navigate(self.active, crate::panelload::Nav::HistoryForward, cx);
        cx.notify();
    }

    /// `directory_history_list`: історія каталогів під верхнім краєм панелі.
    pub(crate) fn history(&mut self, _: &History, window: &mut Window, cx: &mut Context<Self>) {
        let dirs = self.list(self.active).history().to_vec();
        let items: Vec<String> = dirs.iter().map(|p| p.display()).collect();
        let anchor = self.panel_origin(self.active, window);
        // Історія каталогів: показ — синтаксис MC, вибір — сам шлях за номером,
        // а не розбір показаного (PF-1.2, R-357).
        self.show_history("Directory history", crate::chooser::ChooserKeys::Plain, items, None, anchor, window, move |this, end, _, _, cx| {
            if let crate::chooser::ChooserEnd::Chosen(index) = end
                && let Some(path) = dirs.get(index).cloned()
            {
                this.navigate(this.active, crate::panelload::Nav::Load(path), cx);
            }
        });
        cx.notify();
    }

    /// Лівий верхній кут панелі в знакомісцях (`WIDGET (panel)->rect`).
    pub(crate) fn panel_origin(&self, side: Side, window: &Window) -> (usize, usize) {
        let (x, y, _, _) = self.panel_rect(side, window);
        (y, x)
    }

    /// Режим ставиться на *іншу* панель, як у MC: дивимось на те, що під
    /// курсором активної.
    /// `side` — бік із дії (меню Left / Right, `create_panel
    /// (MENU_PANEL_IDX, …)`): режим ставиться на нього, а активна панель у
    /// Info чи Quick view не лишається — фокус іде на сусідню
    /// (`quick_view_cmd`). Без боку — як із клавіатури: на сусідню, а
    /// повторно — назад у Listing.
    pub(crate) fn set_other_mode(&mut self, mode: PanelMode, side: Option<Side>, cx: &mut Context<Self>) {
        if let Some(side) = side {
            if self.set_mode(side, mode) && side == self.active && mode != PanelMode::Listing {
                self.set_active(side.other(), cx);
            }
            cx.notify();
            return;
        }
        let other = self.active.other();
        self.set_mode(other, if self.mode(other) == mode { PanelMode::Listing } else { mode });
        cx.notify();
    }

    pub(crate) fn panel_info(&mut self, action: &PanelInfo, _w: &mut Window, cx: &mut Context<Self>) {
        self.set_other_mode(PanelMode::Info, action.side, cx);
    }

    pub(crate) fn panel_quick_view(&mut self, action: &PanelQuickView, _w: &mut Window, cx: &mut Context<Self>) {
        self.set_other_mode(PanelMode::QuickView, action.side, cx);
    }

    pub(crate) fn panel_listing(&mut self, action: &PanelListing, _w: &mut Window, cx: &mut Context<Self>) {
        let side = action.side.unwrap_or(self.active.other());
        self.set_mode(side, PanelMode::Listing);
        cx.notify();
    }

    /// Вміст панелі в режимі Info (F-1.18, `info_show_info`, `info.c`):
    /// рядки з третього рядка панелі, з колонки 3 (`File:` — з 2), стільки,
    /// скільки влазить у `rows`. Блоки, атрибути й файлову систему дає Opsbox
    /// у фоні; до відповіді панель тримає попередній вміст і міняє його
    /// одним кадром (O-1.4): рядки без даних Opsbox показують лише запис, для
    /// якого Opsbox їх не дав (VFS, помилка).
    pub(crate) fn info_lines(&self, rows: usize, columns: usize, cx: &mut Context<Self>) -> Vec<String> {
        let Some(entry) = self.list(self.active).selected() else {
            return Vec::new();
        };
        let Some(info) = self.path_info(entry, cx) else {
            return match self.session.info_shown.borrow().as_ref() {
                Some((shown_rows, shown_columns, lines)) if (*shown_rows, *shown_columns) == (rows, columns) => lines.clone(),
                _ => Vec::new(),
            };
        };
        let lines = self.info_text(entry, info, rows, columns);
        *self.session.info_shown.borrow_mut() = Some((rows, columns, lines.clone()));
        lines
    }

    /// Рядки Info запису `entry` з даними Opsbox `info` (`None` — Opsbox їх
    /// не дав).
    fn info_text(&self, entry: &mc_panel::FileEntry, info: Option<mc_session::PathInfo>, rows: usize, columns: usize) -> Vec<String> {
        // Таблиці машини Opsbox — лише там, де номери ті самі (R-230).
        let (owner, group) = self.owner_names(&entry.path(), entry.uid, entry.gid, entry.user.as_ref(), entry.group.as_ref());
        // `i18n_adjust`: ширина «File: %s» і ще 2 — від повної ширини панелі
        // з рамкою, як `w->cols` MC (`info.c:150`); `columns` — без рамки.
        let fit = (columns + 2).saturating_sub("File: %s".len() + 2);
        // Filesystem і Device — за місцем, що лишилось у рядку всередині
        // рамки після підпису: MC на довгій точці монтування малює поверх
        // правої рамки, а тут середнє обрізання не перекривається правим
        // (R-154).
        let fit_fs = columns.saturating_sub("  Filesystem: ".len());
        let mut lines = vec![format!(" File: {}", mc_text::truncate_middle(&entry.display_name(), fit))];
        let location = info.as_ref().map_or_else(|| format!("{:X}h", entry.inode), |info| format!("{:X}h:{:X}h", info.dev, info.ino));
        lines.push(format!("  Location:   {location}"));
        lines.push(format!("  Mode:       {} ({:04o})", mc_panel::mode_column(entry), entry.mode & 0o7777));
        lines.push(format!("  Attributes: {}", info.as_ref().and_then(|info| info.attrs.clone()).unwrap_or_else(|| "unavailable".into())));
        lines.push(format!("  Links:      {}", entry.nlink));
        lines.push(format!("  Owner:      {owner}/{group}"));
        let kind = entry.mode & libc::S_IFMT;
        if kind == libc::S_IFCHR || kind == libc::S_IFBLK {
            lines.push(format!("  Dev. type: major {}, minor {}", libc::major(entry.rdev), libc::minor(entry.rdev)));
        } else {
            // Порахований Ctl-Space розмір каталогу — як у колонці розміру (R-211).
            let mut size = format!("  Size:       {}", mc_panel::size_trunc_len(entry.dir_size.unwrap_or(entry.size), 9, 0));
            if let Some(info) = &info {
                size.push_str(&format!(" ({} {})", info.blocks, if info.blocks == 1 { "block" } else { "blocks" }));
            }
            lines.push(size);
        }
        lines.push(format!("  Changed:    {}", mc_panel::file_date(entry.ctime)));
        lines.push(format!("  Modified:   {}", mc_panel::file_date(entry.mtime)));
        lines.push(format!("  Accessed:   {}", mc_panel::file_date(entry.atime)));
        let fs = info.as_ref().and_then(|info| info.fs.as_ref());
        lines.push(format!("  Filesystem: {}", mc_text::truncate_middle(fs.map_or("", |fs| fs.mount_point.as_str()), fit_fs)));
        lines.push(format!("  Device:     {}", mc_text::truncate_middle(fs.map_or("", |fs| fs.device.as_str()), fit_fs)));
        lines.push(match fs {
            Some(fs) => format!("  Type:       {} ({:X}h)", fs.fs_type, fs.fs_dev),
            None => "  Type:       non-local vfs".to_string(),
        });
        lines.push(match fs {
            Some(fs) if fs.avail_kib != 0 || fs.total_kib != 0 => format!(
                "  Free space: {} / {} ({}%)",
                mc_panel::size_trunc_len(fs.avail_kib, 5, 1),
                mc_panel::size_trunc_len(fs.total_kib, 5, 1),
                (100 * fs.avail_kib as u128).checked_div(fs.total_kib as u128).unwrap_or(0)
            ),
            _ => "  No space information".to_string(),
        });
        lines.push(match fs {
            Some(fs) if fs.free_nodes != 0 || fs.nodes != 0 => format!(
                "  Free nodes: {} / {} ({}%)",
                fs.free_nodes,
                fs.nodes,
                (100 * fs.free_nodes as u128).checked_div(fs.nodes as u128).unwrap_or(0)
            ),
            _ => "  No node information".to_string(),
        });
        // `switch (w->lines - 2)`: рядки, що не влазять, не друкуються.
        lines.truncate(rows);
        lines
    }

    /// Дані Info запису з кешу (`Some(None)` — Opsbox їх не дав); немає —
    /// запит у фоні й `None`.
    fn path_info(&self, entry: &mc_panel::FileEntry, cx: &mut Context<Self>) -> Option<Option<mc_session::PathInfo>> {
        let path = entry.path();
        let key: crate::session_view::InfoKey = (path.display(), entry.mtime, entry.ctime);
        if let Some((cached, info)) = self.session.info_cache.borrow().as_ref()
            && *cached == key
        {
            return Some(info.clone());
        }
        // Без сесії даних не буде: рядки — без них, а не попередній запис.
        let Some(host) = self.quiet() else {
            return Some(None);
        };
        if self.session.info_loading.borrow().as_ref() != Some(&key) {
            *self.session.info_loading.borrow_mut() = Some(key.clone());
            // Звичайна панель — запис її `Dir` (`child` і `info` конвеєром);
            // панелізована — вузол за повним шляхом (PT-6.19). Обидва — одне
            // очікування.
            let list = self.list(self.active);
            let held = self.content(self.active).watch.as_ref().filter(|held| !list.panelized && held.path == list.cwd);
            let read: futures::future::LocalBoxFuture<'static, _> = match held {
                Some(held) => Box::pin(held.dir.info(&entry.name)),
                None => Box::pin(host.files().info(&path)),
            };
            cx.spawn(async move |this, cx| {
                let info = read.await.ok();
                this.update(cx, |this, cx| {
                    if this.session.info_loading.borrow().as_ref() == Some(&key) {
                        *this.session.info_loading.borrow_mut() = None;
                        *this.session.info_cache.borrow_mut() = Some((key, info));
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        None
    }

    /// Вміст панелі в режимі швидкого перегляду (F-1.19): початок файла
    /// під курсором або картинка. Читає Opsbox (P-6.2) у фоні; кадр бере
    /// готове з кешу, поки файл і розмір панелі ті самі, а до того показує
    /// шлях.
    pub(crate) fn quick_view(&self, rows: usize, columns: usize, cx: &mut Context<Self>) -> QuickView {
        let Some(entry) = self.list(self.active).selected() else {
            return QuickView::Lines(Vec::new());
        };
        if entry.is_dir() {
            return QuickView::Lines(vec![String::new(), "  <DIR>".to_string()]);
        }
        let path = entry.path();
        let key = (
            std::path::PathBuf::from(path.display()),
            Some(entry.size),
            Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(entry.mtime.max(0) as u64)),
            rows,
            columns,
        );
        if let Some((cached, view)) = self.session.quick_view_cache.borrow().as_ref()
            && *cached == key
        {
            return view.clone();
        }
        let image = crate::views::image_format(std::path::Path::new(&entry.name))
            .filter(|_| entry.size <= crate::views::IMAGE_MAX);
        if self.session.quick_view_loading.borrow().as_ref() != Some(&key)
            && let Some(host) = self.quiet()
        {
            *self.session.quick_view_loading.borrow_mut() = Some(key.clone());
            // Читання — через 100 мс після останнього руху курсора, а
            // попередній запит кидається разом зі своїм читанням (I-10.14,
            // R-210): курсор, що пробігає список, не читає кожного файла.
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
                let view = quick_view_read(host, path, image, rows, columns)
                    .await
                    .unwrap_or_else(|err| QuickView::Lines(err.to_string().lines().map(|l| format!("  {l}")).collect()));
                this.update(cx, |this, cx| {
                    if this.session.quick_view_loading.borrow().as_ref() == Some(&key) {
                        *this.session.quick_view_loading.borrow_mut() = None;
                        *this.session.quick_view_cache.borrow_mut() = Some((key, view));
                        cx.notify();
                    }
                })
                .ok();
            });
            *self.session.quick_view_task.borrow_mut() = Some(task);
        }
        // До відповіді — попередній показаний вміст, і новий стає одним
        // кадром, як Info (DR-349, R-213); шлях — лише коли показаного нема.
        if let Some((_, view)) = self.session.quick_view_cache.borrow().as_ref() {
            return view.clone();
        }
        QuickView::Lines(vec![String::new(), format!("  {}", entry.path().display())])
    }

    /// Адресат позначок операції: активна панель у своєму каталозі, якщо
    /// джерела — її позначені записи.
    pub(crate) fn marks_target(&self, targets: &[crate::operations::Target]) -> Option<crate::fsop::Marked> {
        self.targets_are_marked(targets).then(|| crate::fsop::Marked { panel: self.panel_in_target(self.active), paths: targets.iter().map(|target| target.path.clone()).collect() })
    }

    /// Джерела операції — це позначені записи активної панелі, а не запис під
    /// курсором.
    pub(crate) fn targets_are_marked(&self, targets: &[crate::operations::Target]) -> bool {
        let list = self.list(self.active);
        if list.marked.is_empty() {
            return false;
        }
        // Множина шляхів позначених — раз, а не пара на кожне джерело:
        // тисячі позначених інакше вішали вікно на старті операції (R-145).
        let marked: std::collections::HashSet<mc_vfs::VfsPath> = list.marked.iter().filter_map(|index| list.entries().get(*index).map(|entry| entry.path())).collect();
        targets.iter().all(|target| marked.contains(&target.path))
    }

    /// Після операції перечитуються обидві панелі: призначення теж змінилось.
    /// Курсор і позначки лишаються на тих самих іменах.
    pub(crate) fn refresh_both(&mut self, cx: &mut Context<Self>) {
        for side in [Side::Left, Side::Right] {
            self.reload_panel(side, cx);
        }
        cx.notify();
    }

    /// Архів у обсязі M — лише для читання (F-11.2), тож операції запису в
    /// ньому не починаються взагалі.
    /// Записи, над якими операція: позначені, інакше — під курсором;
    /// `single` — лише під курсором.
    pub(crate) fn operation_targets(&self, single: bool) -> Vec<crate::operations::Target> {
        let list = self.list(self.active);
        if list.marked.is_empty() || single {
            return list
                .selected()
                .filter(|e| !e.is_parent)
                .map(crate::operations::Target::of)
                .into_iter()
                .collect();
        }
        let mut marked: Vec<usize> = list.marked.iter().copied().collect();
        marked.sort_unstable();
        // Кілька збігів `grep -n` в одному файлі — кілька записів, але один
        // файл: операція отримує його раз.
        let mut seen = std::collections::HashSet::new();
        marked
            .into_iter()
            .filter_map(|i| list.entries().get(i))
            .filter(|e| !e.is_parent)
            .map(|e| crate::operations::Target::of(e))
            .filter(|target| seen.insert(target.path.display()))
            .collect()
    }

    /// Copy, Move чи Delete на «..» без позначених — помилка, як
    /// `panel_operate_init` (`file.c:1823`, B-129), а не тиша.
    pub(crate) fn refuse_parent(&mut self, single: bool, cx: &mut Context<Self>) {
        let list = self.list(self.active);
        if (list.marked.is_empty() || single) && list.selected().is_some_and(|e| e.is_parent) {
            self.modals.error("Cannot operate on \"..\"!");
            cx.notify();
        }
    }

}

/// Рядки екрана Code layer (ST-2.1): рядки вікна мінус strip.
pub(crate) fn code_screen_rows(window_rows: usize, strip_rows: usize) -> usize {
    window_rows.saturating_sub(strip_rows)
}

/// Рядки екрана Code layer, від яких панель рахує вікно списку (ST-2.3):
/// strip береться не вищим, ніж у спокої, тож strip команди й паузи список не
/// зсуває.
pub(crate) fn list_window_code_rows(window_rows: usize, strip_rows: usize, rest_rows: usize) -> usize {
    code_screen_rows(window_rows, strip_rows.min(rest_rows))
}

/// Рядки тексту Viewer, Editor, Source і Diff (ST-2.3): екран Code layer без
/// їхнього рядка стану згори, тож коротшають вони так само, як від меншого
/// вікна.
pub(crate) fn file_text_rows(code_rows: usize) -> usize {
    code_rows.saturating_sub(1)
}

/// Рядків списку в панелі заввишки `panel_rows` (`panel_lines`, `panel.c`):
/// мінус дві рамки й шапка колонок, і ще два — лінія й сам mini-status.
pub(crate) fn panel_list_rows(panel_rows: usize, mini_status: bool) -> usize {
    let mini = if mini_status { 2 } else { 0 };
    panel_rows.saturating_sub(3 + mini).max(1)
}

/// Найменша висота панелі MC (`MINHEIGHT`, `mc/src/filemanager/layout.c:117`):
/// нижчими панелі не стають і від strip (ST-2.4).
pub(crate) const PANEL_MINHEIGHT: usize = 5;

/// Прямокутник панелі на екрані Code layer `cols`×`lines` — x, y, ширина,
/// висота (`setup_panels`, `layout.c:775`, з `check_split`). `lines` — рядки
/// вікна мінус strip (ST-2.3): рамки, шапка й mini-status — частини самої
/// панелі, тож від меншої висоти панель лише коротшає. `full` — панель у
/// форматі `full` при вертикальному поділі.
pub(crate) fn panel_rect_for(layout: &mc_config::Layout, full: bool, side: Side, cols: usize, lines: usize) -> (usize, usize, usize, usize) {
    const MINWIDTH: usize = 12;
    const MINHEIGHT: usize = PANEL_MINHEIGHT;
    let l = layout;
    let height = lines.max(1);
    if l.vertical_split {
        let left = if l.vertical_equal || l.left_panel_size == 0 {
            cols / 2
        } else {
            l.left_panel_size.clamp(MINWIDTH.min(cols), cols.saturating_sub(MINWIDTH).max(MINWIDTH.min(cols)))
        };
        // Long — формат `full`: панель на всю ширину (`panel_update_cols`).
        if full {
            return (0, 0, cols, height);
        }
        match side {
            Side::Left => (0, 0, left, height),
            Side::Right => (left, 0, cols - left, height),
        }
    } else {
        let top = if l.horizontal_equal || l.top_panel_size == 0 {
            height / 2
        } else {
            l.top_panel_size.clamp(MINHEIGHT.min(height), height.saturating_sub(MINHEIGHT).max(MINHEIGHT.min(height)))
        };
        match side {
            Side::Left => (0, 0, cols, top),
            Side::Right => (0, top, cols, height - top),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_config::Layout;

    const WINDOW: usize = 30;
    const COLUMNS: usize = 80;

    /// Список із `count` файлів.
    fn list(count: usize) -> FileList {
        let meta = mc_vfs::Meta {
            file_type: mc_vfs::FileType::File,
            size: 0,
            mode: 0o100644,
            nlink: 1,
            uid: 0,
            gid: 0,
            user: None,
            group: None,
            mtime: 0,
            atime: 0,
            ctime: 0,
            inode: 0,
            dev: 0,
            rdev: 0,
            atime_nsec: 0,
            mtime_nsec: 0,
        };
        let entries = (0..count)
            .map(|i| mc_vfs::DirEntry { name: format!("f{i:03}").into(), meta: meta.clone(), link_target: None, link_is_dir: false, stale_link: false, link_is_exe: false })
            .collect();
        let mut list = FileList::new("/t");
        list.open(mc_panel::Listing::new(mc_vfs::VfsPath::Local("/t".into()), entries, None, None, None));
        list
    }

    /// Рядків списку лівої панелі при вертикальному поділі, коли strip
    /// займає `strip` рядків вікна.
    fn items(strip: usize) -> usize {
        let rect = panel_rect_for(&Layout::default(), false, Side::Left, COLUMNS, code_screen_rows(WINDOW, strip));
        panel_list_rows(rect.3, true)
    }

    /// ST-10.4: прямокутники панелей — тим самим правилом від висоти вікна
    /// мінус strip, при вертикальному й горизонтальному поділі і з панеллю
    /// `full`.
    #[test]
    fn прямокутники_панелей_від_висоти_мінус_strip() {
        let vertical = Layout::default();
        let horizontal = Layout { vertical_split: false, ..Layout::default() };
        for strip in [0, 1, 5] {
            let lines = code_screen_rows(WINDOW, strip);
            assert_eq!(lines, WINDOW - strip);
            assert_eq!(panel_rect_for(&vertical, false, Side::Left, COLUMNS, lines), (0, 0, 40, lines));
            assert_eq!(panel_rect_for(&vertical, false, Side::Right, COLUMNS, lines), (40, 0, 40, lines));
            assert_eq!(panel_rect_for(&vertical, true, Side::Left, COLUMNS, lines), (0, 0, COLUMNS, lines));
            let top = lines / 2;
            assert_eq!(panel_rect_for(&horizontal, false, Side::Left, COLUMNS, lines), (0, 0, COLUMNS, top));
            assert_eq!(panel_rect_for(&horizontal, false, Side::Right, COLUMNS, lines), (0, top, COLUMNS, lines - top));
        }
    }

    /// ST-2.3, B-166: strip виріс під командою — вікно списку рахується від
    /// висоти спокою, і список не зсувається, навіть коли курсор на
    /// останньому видимому рядку і strip його закриває.
    #[test]
    fn вікно_списку_коли_strip_росте() {
        let rest = items(1);
        let window = |strip: usize| {
            let rect = panel_rect_for(&Layout::default(), false, Side::Left, COLUMNS, list_window_code_rows(WINDOW, strip, 1));
            panel_list_rows(rect.3, true)
        };
        assert_eq!(window(5), rest);
        let mut list = list(100);
        list.adjust_top(rest);
        list.move_to(rest - 1);
        list.adjust_top(window(5));
        assert_eq!(list.top, 0, "список стоїть");
        list.adjust_top(window(1));
        assert_eq!(list.top, 0, "strip меншає — список стоїть");
    }

    /// ST-10.4: список у кінці, вікно стало вищим — унизу нема порожніх
    /// рядків (`adjust_top_file`), як від зміни розміру вікна.
    #[test]
    fn список_у_кінці_коли_вікно_вищає() {
        let (low, high) = (items(5), items(1));
        let mut list = list(100);
        let len = list.entries().len();
        list.adjust_top(low);
        list.move_to(len - 1);
        list.adjust_top(low);
        assert_eq!(list.top + low, len);
        list.adjust_top(high);
        assert_eq!(list.top + high, len, "останній запис — у нижньому рядку");
    }

    /// ST-10.4: висоти Viewer, Editor, Source і Diff — рядки вікна мінус
    /// strip, без їхнього рядка стану; у спокої під ними strip нуль, і висота
    /// та сама, що й досі.
    #[test]
    fn висоти_файлових_екранів() {
        assert_eq!(file_text_rows(code_screen_rows(WINDOW, 0)), WINDOW - 1);
        assert_eq!(file_text_rows(code_screen_rows(WINDOW, 5)), WINDOW - 6);
        assert_eq!(file_text_rows(code_screen_rows(1, 1)), 0);
    }
}
