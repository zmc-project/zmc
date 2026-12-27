//! Файл на екрані (SPEC I-3.3b, DR-064, DR-065): один файл — один
//! екран у двох режимах. Перегляд показує файл найкращим для нього способом —
//! сирці редактором Zed read-only з підсвіткою, Markdown відрендереним,
//! картинки картинками, інше — дією View з `mc.ext.ini`, великий чи бінарний
//! файл — `mc_viewer`. Редагування — редактор. View (F3) і Edit (F4)
//! перемикають режим того самого файла; View (F3) у перегляді, ScreenClose
//! (F10, Esc) — закривають файл, змінений — з питанням.

use std::path::{Path, PathBuf};

use gpui::StyledImage as _;

use crate::markdown::MarkdownView;

use mc_vfs::VfsPath;

use super::*;

pub(crate) use crate::open::{FileMode, FileScreen, FileView, GotoBy};

/// Формати, які малює GPUI (`gpui::ImageFormat`).
const IMAGES: [&str; 9] = ["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "tif", "tiff"];

/// Ім'я місця документа: без імені — порожнє (редактор без файла).
pub(crate) fn name_of_place(place: &mc_vfs::DocPlace) -> PathBuf {
    place.path().map(name_of).unwrap_or_default()
}

/// Ім'я файла екрана як шлях — лише для того, що судить за іменем:
/// розширення, мова редактора, рядок стану (B-123). На машину з ним не йдуть.
pub(crate) fn name_of(path: &VfsPath) -> PathBuf {
    match path {
        VfsPath::Local(local) => local.clone(),
        other => PathBuf::from(other.display()),
    }
}

pub(crate) fn is_image(path: &Path) -> bool {
    image_format(path).is_some()
}

/// Формат картинки за розширенням.
pub(crate) fn image_format(path: &Path) -> Option<gpui::ImageFormat> {
    use gpui::ImageFormat::*;
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    IMAGES.contains(&extension.as_str()).then_some(())?;
    Some(match extension.as_str() {
        "png" => Png,
        "jpg" | "jpeg" => Jpeg,
        "gif" => Gif,
        "webp" => Webp,
        "svg" => Svg,
        "bmp" => Bmp,
        _ => Tiff,
    })
}

/// Найбільша картинка, що показується картинкою (P-6.2); більша — простим
/// переглядачем.
pub(crate) const IMAGE_MAX: u64 = 64 * 1024 * 1024;

/// Текст для вигляду вікна (FO-5.1): розмір відомий, у перших 8 КіБ нема
/// нуль-байта й поламаного UTF-8; порогу розміру нема. Файл без розміру
/// (`/proc`) — простому переглядачу.
pub(crate) fn is_text(probe: &mc_session::Probe) -> bool {
    if probe.whole || probe.size == 0 {
        return false;
    }
    let head = &probe.head[..probe.head.len().min(8192)];
    if head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        // Обрізаний посередині знак у кінці шматка — не помилка, якщо файл
        // довший за шматок; кінець самого файла — помилка.
        Err(err) => err.error_len().is_none() && (head.len() as u64) < probe.size,
    }
}

impl McShell {
    // --- Доступ до активного файла --------------------------------------

    pub(crate) fn file(&self) -> Option<&FileScreen> {
        match self.screen() {
            Screen::File(file) => Some(file),
            _ => None,
        }
    }

    pub(crate) fn file_mut(&mut self) -> Option<&mut FileScreen> {
        match self.screen_mut() {
            Screen::File(file) => Some(file),
            _ => None,
        }
    }

    /// Редактор активного файла в режимі редагування.
    pub(crate) fn active_editor(&self) -> Option<&mc_editor::McEditor> {
        self.file()
            .filter(|f| f.mode() == FileMode::Edit)
            .and_then(|f| f.editor())
    }

    pub(crate) fn active_editor_mut(&mut self) -> Option<&mut mc_editor::McEditor> {
        self.file_mut()
            .filter(|f| f.mode() == FileMode::Edit)
            .and_then(|f| f.editor_mut())
    }

    /// Вигляд активного файла в режимі перегляду.
    pub(crate) fn active_view(&self) -> Option<&FileView> {
        self.file().and_then(FileScreen::shown_view)
    }

    pub(crate) fn active_view_mut(&mut self) -> Option<&mut FileView> {
        self.file_mut().and_then(FileScreen::shown_view_mut)
    }

    pub(crate) fn active_source(&self) -> Option<&mc_editor::McEditor> {
        self.active_view().and_then(FileView::source)
    }

    pub(crate) fn active_source_mut(&mut self) -> Option<&mut mc_editor::McEditor> {
        self.active_view_mut().and_then(FileView::source_mut)
    }

    pub(crate) fn active_text_viewer(&self) -> Option<&mc_viewer::Viewer> {
        self.active_view().and_then(FileView::viewer)
    }

    pub(crate) fn active_text_viewer_mut(&mut self) -> Option<&mut mc_viewer::Viewer> {
        self.active_view_mut().and_then(FileView::viewer_mut)
    }

    pub(crate) fn active_markdown(&self) -> Option<&gpui::Entity<MarkdownView>> {
        self.active_view().and_then(FileView::markdown)
    }

    /// Активний екран — файл у режимі перегляду.
    pub(crate) fn is_viewing(&self) -> bool {
        self.file().is_some_and(|f| f.mode() == FileMode::View)
    }

    /// Номер екрана файла документа зі зв'язком `id`.
    pub(crate) fn file_id_by_doc(&self, id: u64) -> Option<u64> {
        self.screens_with_ids().find_map(|(screen, file)| matches!(file, Screen::File(file) if file.has_doc(id)).then_some(screen))
    }

    /// Екран файла документа зі зв'язком `id`.
    pub(crate) fn file_by_doc_mut(&mut self, id: u64) -> Option<&mut FileScreen> {
        let screen = self.file_id_by_doc(id)?;
        self.file_by_id_mut(screen)
    }

    /// Шлях файла, що в перегляді.
    pub(crate) fn view_path(&self) -> Option<VfsPath> {
        self.file()
            .filter(|f| f.mode() == FileMode::View)
            .and_then(|f| f.named().cloned())
    }

    // --- Відкриття ---------------------------------------------------------

    // --- Режими ------------------------------------------------------------

    // --- Закриття ------------------------------------------------------------

    /// `save_file_position`: позиція екрана файла, у якому б режимі він не
    /// був (SPEC I-18.12). Формат MC — `рядок;колонка;зміщення`: рядок і
    /// колонка — каретки (редактора ще не було — верхній рядок, колонка 0),
    /// зміщення — початку верхнього рядка. Так запис розуміє й сам MC:
    /// редактор бере рядок і колонку, переглядач — зміщення. Екран — за
    /// номером (OP-4.4): закриття неактивного екрана теж пише його позицію,
    /// а не позицію того, що згори. Пише позицію пункт екрана (PT-5.11):
    /// закриття — `Entry.close`, такт стану вікна — `Entry.savePos`.
    pub(crate) fn screen_position(&self, id: u64, window: &mut Window, cx: &mut Context<Self>) -> Option<mc_textfile::FilePos> {
        self.file_by_id(id)?.named()?;
        let (top, offset) = self.screen_top(id, window, cx)?;
        // Каретка — місцем у файлі через перекладач екрана: на першому етапі
        // F4 рядок файла, а не вікна; поки `base` невідомий — «невідомий»
        // рядок (FS-1.4, R-122). Колонка — знакомісце, як `curs_col` у
        // `filepos` MC (B-125).
        // Колонка — знакомісце з табуляцією редактора, тим самим правилом, яким
        // її читає `place_caret_screen` (SS-1.3, R-49).
        let tab = self.file_by_id(id).and_then(|file| file.editor()).map_or(8, |editor| editor.tab_size(cx));
        let (line, column) = match self.caret_place(id, mc_textfile::place::ColumnUnit::Screen(tab), cx) {
            Some(crate::open::Placed::At(place)) => match place.column {
                mc_textfile::place::FileColumn::Screen(column) => (place.line as i64 + 1, column as i64),
                _ => (place.line as i64 + 1, 0),
            },
            Some(crate::open::Placed::Unknown) => (0, 0),
            None => (top.map_or(0, |top| i64::from(top) + 1), 0),
        };
        let file = self.file_by_id(id)?;
        // Закладки — редактора документа (у нього вони свої, рядками файла);
        // інакше — екрана: вигляд вікна, перший етап і перегляд їх не
        // затирають (FS-1.5, SS-1.1, R-08, R-46).
        let bookmarks = match (file.doc(), file.editor()) {
            (Some(_), Some(editor)) => editor.bookmark_lines(cx),
            _ => file.saved_bookmarks.clone(),
        };
        Some(mc_textfile::FilePos { line, column, offset, bookmarks })
    }

    /// Що згори на екрані `id`: рядок файла, коли він відомий, і зміщення у
    /// файлі. Рядок простого переглядача — «невідомий» (так пише й переглядач
    /// MC).
    pub(crate) fn screen_top(&self, id: u64, window: &mut Window, cx: &mut Context<Self>) -> Option<(Option<u32>, u64)> {
        let shown = self.file_by_id(id)?.shown()?;
        let (top, offset) = shown.top(window, cx)?;
        Some(match shown {
            // Вікно файла (FO-3.5, FO-4.7): зміщення верху — у файлі; рядок —
            // відомий лише з `base`, інакше «невідомий».
            crate::open::Shown::Source(state, Some(win)) | crate::open::Shown::Editor(state, Some(win)) => {
                let ((row, col), _) = state.visible_points(cx);
                (win.base.map(|base| (base + u64::from(row)) as u32), win.offset_of(row, col as usize))
            }
            // Зміщення у файлі, а не в буфері (FO-3.5): `\r` і сторінка.
            crate::open::Shown::Source(state, None) | crate::open::Shown::Editor(state, None) => (top, state.file_offset_of(offset as usize, cx)),
            _ => (top, offset),
        })
    }

    /// Позиція екрана `id`, що лишається відкритим (такт стану вікна, S-2.3),
    /// — його пункту без закриття (`Entry.savePos`, PT-5.11).
    pub(crate) fn remember_position(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pos) = self.screen_position(id, window, cx) else {
            return;
        };
        let Some(path) = self.file_by_id(id).and_then(|file| file.named().cloned()) else {
            return;
        };
        // Екран без пункту позиції не пише — і кеша не чіпає (R-267).
        if self.file_by_id(id).is_none_or(|file| file.entry_key().is_none()) {
            return;
        }
        // Та сама позиція вже в базі.
        if !self.link.position_unsaved(&path, &pos) {
            return;
        }
        if let Some(save) = self.file_by_id(id).and_then(|file| file.save_position(&pos)) {
            cx.spawn(async move |_, _| save.await).detach();
        }
    }

    /// Позицію екрана `id` пише закриття пункту: кеш такту — і про неї,
    /// інакше такт, що бачить ту саму позицію знову, її не пошле (R-267).
    pub(crate) fn position_closed(&mut self, id: u64, pos: Option<&mc_textfile::FilePos>) {
        if let (Some(path), Some(pos)) = (self.file_by_id(id).and_then(|file| file.named().cloned()), pos)
            && self.file_by_id(id).is_some_and(|file| file.entry_key().is_some())
        {
            self.link.position_unsaved(&path, pos);
        }
    }

    /// Що робити, коли файл закрито: сусідній файл, якщо екран його ніс
    /// (FileNext / FilePrev).
    pub(crate) fn after_close_file(&mut self, next: Option<VfsPath>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = next {
            self.open_file(crate::open::OpenRequest::view(path), window, cx);
        }
    }

    /// F1 (`ShowPanels`): панелі зверху Code layer; із Shell layer — спершу
    /// сховати shell (SPEC §35.3). Файл лишається.
    pub(crate) fn show_panels(&mut self, _: &ShowPanels, window: &mut Window, cx: &mut Context<Self>) {
        if self.return_to_dialog(window, cx) {
            return;
        }
        self.leave_terminal(window, cx);
        self.activate_panels();
        self.focus_active(window, cx);
        cx.notify();
    }

    /// FileNext / FilePrev (Ctl-f / Ctl-b, `mcview_load_next_prev`):
    /// сусідній файл активної панелі по колу, каталоги минаючи; курсор панелі
    /// йде за ним. Поточний файл закривається (змінений — з питанням), на
    /// його місці — сусідній у перегляді.
    pub(crate) fn view_next_prev(&mut self, direction: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.view_path() else {
            return;
        };
        let list = self.list(self.active);
        let count = list.entries().len();
        if count == 0 {
            return;
        }
        let start = list
            .entries()
            .iter()
            .position(|e| e.path() == current)
            .unwrap_or(list.cursor);
        let mut i = start as isize;
        loop {
            i = (i + direction).rem_euclid(count as isize);
            if i as usize == start || !list.entries()[i as usize].sorts_as_dir() {
                break;
            }
        }
        let index = i as usize;
        // Сусідній файл — шлях запису панелі, де б вона не стояла (B-123).
        let path = list.entries()[index].path();
        self.active_list_mut().move_to(index);
        // Сусідній файл — у крок закриття, а не в екран заздалегідь: закриття,
        // що вже чекає запису, лишається своїм (SPEC save-end SE-3.1, R-202).
        self.close_active_then(Some(path), window, cx);
    }

    // --- Перегляд ------------------------------------------------------------

    /// Прокрутка переглядача: відрендерений Markdown і редактор read-only.
    /// `false` — екран інший.
    pub(crate) fn view_scroll(
        &mut self,
        how: crate::markdown::MarkdownScroll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::markdown::MarkdownScroll;
        use crate::scrolling::Shift;
        if self.markdown_scroll(how, window, cx) {
            return true;
        }
        // Вікно файла: числа рядка стану просить перша дія людини (FO-2.6).
        let id = self.active_screen();
        if let Some(win) = self.file().and_then(FileScreen::win) {
            // Ctl-Home / Ctl-End — на початок і кінець файла через вікно
            // (FO-4.2, FO-4.5).
            let jump = matches!(how, MarkdownScroll::Top) && win.start > 0;
            let to_end = matches!(how, MarkdownScroll::Bottom);
            // Пошук — від верху видимого; низ файла — від його кінця
            // (`mcview_movement_fixups`, FS-4.3, R-72).
            let size = win.size;
            let from = match how {
                MarkdownScroll::Bottom => size,
                _ => 0,
            };
            if let Some(win) = self.file_mut().and_then(FileScreen::win_mut) {
                win.search_from = from;
            }
            self.window_base(id, cx);
            self.window_lines(id, cx);
            if jump {
                self.aim_screen(id, crate::open::Aim::Edge { bottom: false, size: None }, false, window, cx);
                return true;
            }
            // Ctl-End — з новим розміром файла (FS-4.10, R-76).
            if to_end {
                self.window_to_end(window, cx);
                return true;
            }
        }
        let found = crate::editsearch::found_style(&self.theme);
        let paces = crate::scrolling::paces(cx);
        let Some(state) = self.active_source() else {
            return false;
        };
        let rows = state.page_rows(cx) as usize;
        match how {
            MarkdownScroll::Lines(n) => self.text_shift(Shift::Rows(n as i64, paces.line), window, cx),
            MarkdownScroll::Pages(n) => {
                let page = if n.abs() < 1. { rows / 2 } else { rows.saturating_sub(1) };
                let shift = self.hand.page(n > 0., page.max(1), rows, &paces);
                self.text_shift(shift, window, cx);
            }
            MarkdownScroll::Top => state.scroll_edge(false, window, cx),
            MarkdownScroll::Bottom => state.scroll_edge(true, window, cx),
        }
        let Some(state) = self.active_source_mut() else {
            return false;
        };
        // `mcview_movement_fixups`: пошук — від першого видимого рядка, End —
        // від кінця файла; знайдене гасне.
        state.view_search_start = match how {
            MarkdownScroll::Bottom => state.text(cx).len(),
            _ => {
                let top = state.status(window, cx).top_line;
                state.line_offset(top, cx)
            }
        };
        state.show_found(None, found, cx);
        // Вигляд вікна: верх видимого — зміщенням у файлі (FS-4.3).
        if !matches!(how, MarkdownScroll::Bottom)
            && let Some(file) = self.file()
            && let (Some(win), Some(state)) = (file.win(), file.window_editor())
        {
            let ((row, col), _) = state.visible_points(cx);
            let from = win.offset_of(row, col as usize);
            if let Some(win) = self.file_mut().and_then(FileScreen::win_mut) {
                win.search_from = from;
            }
        }
        cx.notify();
        true
    }

    /// ←/→ у переглядачі-редакторі: на `delta` колонок; `None` — до першої.
    pub(crate) fn source_shift(&mut self, delta: Option<isize>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.active_source() else {
            return false;
        };
        state.scroll_columns(delta.map_or(-1e9, |d| d as f64), window, cx);
        cx.notify();
        true
    }

    /// Ctl-w у переглядачі-редакторі: перенос рядків лише для нього.
    pub(crate) fn source_wrap(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.active_source_mut() else {
            return false;
        };
        state.view_wrap = !state.view_wrap;
        state.set_wrap(state.view_wrap, cx);
        self.wrapping_notice(cx);
        cx.notify();
        true
    }

    /// Перенос активного екрана, що почався, довший за секунду — видно
    /// блоком очікування, доки не скінчиться (FO-9.3, FS-5.5, R-279).
    /// Ширина поля змінилась (розмір вікна, смуга номерів): перенос почнеться
    /// з наступним кадром, і блок «Wrapping lines» — тоді ж (FO-9.3, R-68).
    pub(crate) fn wrapping_notice_next_frame(&mut self, cx: &mut Context<Self>) {
        self.with_window(|_, window, cx| cx.on_next_frame(window, |this, _, cx| this.wrapping_notice(cx)), cx);
    }

    pub(crate) fn wrapping_notice(&mut self, cx: &mut Context<Self>) {
        let id = self.active_screen();
        let Some(file) = self.file_by_id(id) else { return };
        let Some(state) = file.shown().and_then(|shown| shown.editor()) else { return };
        let wait = state.wrap_done(cx);
        let notice = self.wait_notice("Wrapping lines", cx);
        let task = cx.spawn(async move |this, cx| {
            wait.await;
            this.update(cx, |this, cx| {
                if let Some(file) = this.file_by_id_mut(id) {
                    file.wrapping = None;
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(file) = self.file_by_id_mut(id) {
            file.wrapping = Some((notice, task));
        }
    }

    /// Рядок стану переглядача-редактора — як у `mc_viewer`: шлях, рядок і
    /// скільки прочитано.
    pub(crate) fn render_source(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(state) = self.active_source() else {
            return div().into_any_element();
        };
        let columns = self.metrics.columns_in(window.viewport_size().width);
        let status = state.status(window, cx);
        let right = match self.file().and_then(FileScreen::win) {
            // Вікно файла (FO-4.4): відсоток — за байтами, відомий одразу;
            // рядок і рядків — коли Opsbox їх порахував, а до того зміщення
            // верху й розмір у КіБ, як у `mc_viewer`.
            Some(win) => {
                let ((top_row, top_col), (bottom_row, bottom_col)) = state.visible_points(cx);
                let bottom = win.offset_of(bottom_row, bottom_col as usize).min(win.size);
                let percent = (bottom * 100).checked_div(win.size).map_or(100, |percent| percent.min(100));
                match (win.base, win.lines) {
                    (Some(base), Some(lines)) => format!("{:>9}/{}  {percent:>3}%", base + u64::from(top_row) + 1, lines),
                    _ => format!("{:>9}/{}K  {percent:>3}%", win.offset_of(top_row, top_col as usize), win.size.div_ceil(1024)),
                }
            }
            None => {
                let (top_line, lines) = (status.top_line, status.lines);
                let percent = if lines <= 1 {
                    100
                } else {
                    (top_line as usize * 100 / (lines as usize - 1).max(1)).min(100)
                };
                format!("{:>9}/{}  {percent:>3}%", top_line + 1, lines)
            }
        };
        // Тимчасова копія файла з сервера чи архіву — під адресою оригіналу.
        let shown = self.file().map_or_else(|| state.path.to_string_lossy().into_owned(), FileScreen::shown_name);
        // Документ з незбереженим — «M» після імені кольором помилки, як у
        // редакторі (bigjob doc-journal DJ-5.2). Ознака — документа, а не
        // буфера вигляду: вигляд з тексту репліки й вікно над знімком мають
        // свій буфер без правок (SPEC instant-open FO-8.2, FO-2.7).
        let modified = match self.file() {
            Some(file) if file.editor().is_some() => file.modified(cx),
            Some(file) => match file.win() {
                Some(win) => win.text.modified(),
                None => status.modified,
            },
            None => status.modified,
        };
        let status = mc_editor::Status { modified, ..status };
        let mark = if status.modified { 2 } else { 0 };
        let name = mc_text::truncate_middle(&shown, columns.saturating_sub(right.len() + 2 + mark).max(1));
        let modified_at = status.modified.then(|| mc_text::display_width(&name) + 1);
        let name = if status.modified { format!("{name} M") } else { name };
        let line = format!("{}{right}", pad_right(&name, columns.saturating_sub(right.len())));
        let line_height = self.metrics.line_height;
        let rows = self.file_rows(window);
        state.set_row_pixels(crate::scrolling::row_pixels(&self.metrics));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(self.theme.panel.bg)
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
                    // Каретки в переглядачі нема: клік віддає фокус
                    // редактору Zed, а він малює курсор, — фокус одразу
                    // повертається оболонці. Протягування від цього не рветься.
                    .capture_any_mouse_down(cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                        if event.button == gpui::MouseButton::Left
                            && let Some(state) = this.active_source_mut()
                        {
                            state.mouse_down();
                        }
                        cx.defer_in(window, |this, window, cx| window.focus(&this.focus, cx));
                    }))
                    .capture_any_mouse_up(cx.listener(|_, event: &gpui::MouseUpEvent, window, cx| {
                        if event.button == gpui::MouseButton::Left {
                            cx.defer_in(window, |this, window, cx| {
                                if let Some(state) = this.active_source_mut() {
                                    state.mouse_up(window, cx);
                                }
                                window.focus(&this.focus, cx);
                                this.editor_observed(cx);
                            });
                        }
                    }))
                    // Перенос у переглядачі — по словах, без гачків (DR-061);
                    // гачок ↩ — лише на шві межі шматка (FO-9.6, B-190).
                    .child(self.text_wheel(cx))
                    .child(state.editor.clone())
                    .child(self.record_editor_body(&state.editor, rows, columns, line_height))
                    // Протягування без Sht — виділення вигляду (B-189): жест розпізнає вікно, клік
                    // — на відпусканні, протягування — блок без руху каретки (I-4.17e).
                    .child(mc_widget::screen::record_drag_select(crate::selection::SelectTarget::Viewer.tag()))
                    .child(self.seam_hooks(state.chunk_seams(rows, window, cx), line_height, columns)),
            )
            .into_any_element()
    }

    /// Гачок ↩ одразу за текстом рядка, обірваного межею шматка (FO-9.6,
    /// B-190): рядок файла триває на наступному рядку екрана. Тонка лінія,
    /// як гачки редактора (DR-051), — не знак.
    fn seam_hooks(&self, seams: mc_editor::Seams, line: gpui::Pixels, columns: usize) -> AnyElement {
        let metrics = self.metrics.clone();
        let mut color = self.theme.panel.fg;
        color.a = 0.5;
        gpui::canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let cell = metrics.cell_width;
                let t = metrics.line_thickness;
                for &(row, column) in &seams.rows {
                    let at = column as f32 - seams.left;
                    if at < 0. || at >= columns as f32 {
                        continue;
                    }
                    let top = bounds.origin.y + line * (row as f32 - seams.offset);
                    let x = bounds.origin.x + cell * at;
                    crate::screens::paint_hook(window, &metrics, x, top, cell, line, t, false, color);
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }

    /// Картинка — вписана в екран під рядком стану.
    pub(crate) fn render_image(&self, window: &Window) -> AnyElement {
        let Some(file) = self.file() else {
            return div().into_any_element();
        };
        let path = file.path().clone();
        let Some(FileView::Image(image)) = file.view() else {
            return div().into_any_element();
        };
        let image = image.clone();
        let columns = self.metrics.columns_in(window.viewport_size().width);
        let name = mc_text::truncate_middle(&path.display(), columns.max(1));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(self.theme.panel.bg)
            .child(
                div()
                    .w_full()
                    .bg(self.theme.status_bar.bg)
                    .child(self.text(pad_right(&name, columns), self.theme.status_bar, Some(columns))),
            )
            .child(
                div().flex_1().p(self.metrics.cell_width).child(
                    gpui::img(image)
                        .size_full()
                        .object_fit(gpui::ObjectFit::Contain),
                ),
            )
            .into_any_element()
    }
}
