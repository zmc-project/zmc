//! Файл на екрані (SPEC I-3.3b, DR-064, DR-065): один файл — один
//! екран у двох режимах. Перегляд показує файл найкращим для нього способом —
//! сирці редактором Zed read-only з підсвіткою, Markdown відрендереним,
//! картинки картинками, інше — дією View з `mc.ext.ini`, великий чи бінарний
//! файл — `mc_viewer`. Редагування — редактор. View (F3) і Edit (F4)
//! перемикають режим того самого файла; View (F3) у перегляді, ScreenClose
//! (F10, Esc) — закривають файл, змінений — з питанням.

use std::path::{Path, PathBuf};

use gpui::StyledImage as _;

use crate::markdown_view::MarkdownView;

use mc_vfs::VfsPath;

use super::*;

pub(crate) use crate::open::{AfterSave, FileMode, FileScreen, FileView, GotoBy};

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

/// Найбільший Markdown, що рендериться (колишній `SOURCE_VIEW_MAX`, SPEC
/// instant-open FO-5.1): більший — вигляд вікна, як текст.
pub(crate) const MARKDOWN_RENDER_MAX: u64 = 1024 * 1024;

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
        self.file()
            .filter(|f| f.mode() == FileMode::View)
            .and_then(|f| f.view())
    }

    pub(crate) fn active_view_mut(&mut self) -> Option<&mut FileView> {
        self.file_mut()
            .filter(|f| f.mode() == FileMode::View)
            .and_then(|f| f.view_mut())
    }

    pub(crate) fn active_source(&self) -> Option<&mc_editor::McEditor> {
        match self.active_view() {
            Some(FileView::Source(state)) => Some(state),
            _ => None,
        }
    }

    pub(crate) fn active_source_mut(&mut self) -> Option<&mut mc_editor::McEditor> {
        match self.active_view_mut() {
            Some(FileView::Source(state)) => Some(state),
            _ => None,
        }
    }

    pub(crate) fn active_text_viewer(&self) -> Option<&mc_viewer::Viewer> {
        match self.active_view() {
            Some(FileView::Text(viewer)) => Some(viewer),
            _ => None,
        }
    }

    pub(crate) fn active_text_viewer_mut(&mut self) -> Option<&mut mc_viewer::Viewer> {
        match self.active_view_mut() {
            Some(FileView::Text(viewer)) => Some(viewer),
            _ => None,
        }
    }

    pub(crate) fn active_markdown(&self) -> Option<&MarkdownView> {
        match self.active_view() {
            Some(FileView::Markdown(view)) => Some(view),
            _ => None,
        }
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
        let file = self.file_by_id(id)?;
        file.named()?;
        // Рядок простого переглядача — 0, «невідомий» (так пише й переглядач
        // MC).
        let (mut top, mut offset) = file.body().and_then(|body| body.top(window, cx))?;
        // Вікно файла (FO-3.5, FO-4.7): зміщення верху — у файлі; рядок —
        // відомий лише з `base`, інакше «невідомий».
        if let Some(win) = file.window.as_deref()
            && let Some(crate::open::Body::Source(state) | crate::open::Body::Editor(state)) = file.body()
        {
            let ((row, col), _) = state.visible_points(cx);
            offset = win.offset_of(row, col as usize);
            top = win.base.map(|base| (base + u64::from(row)) as u32);
        } else if let Some(crate::open::Body::Source(state) | crate::open::Body::Editor(state)) = file.body() {
            // Зміщення у файлі, а не в буфері (FO-3.5): `\r` і сторінка.
            offset = state.file_offset_of(offset as usize, cx);
        }
        let (line, column) = match file.editor() {
            // Колонка — знакомісце, як `curs_col` у `filepos` MC (B-125).
            Some(editor) => {
                let (row, column) = editor.caret_screen(cx);
                (i64::from(row) + 1, column.get() as i64)
            }
            None => (top.map_or(0, |top| i64::from(top) + 1), 0),
        };
        let bookmarks = file.editor().map(|editor| editor.bookmark_lines(cx)).unwrap_or_default();
        Some(mc_textfile::FilePos { line, column, offset, bookmarks })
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
        // Та сама позиція вже в базі.
        if !self.link.position_unsaved(&path, &pos) {
            return;
        }
        if let Some(save) = self.file_by_id(id).and_then(|file| file.save_position(&pos)) {
            cx.spawn(async move |_, _| save.await).detach();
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
        self.leave_terminal(window, cx);
        self.activate_panels();
        self.focus_active(window, cx);
        cx.notify();
    }

    /// FileNext / FilePrev (Ctrl+F / Ctrl+B, `mcview_load_next_prev`):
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
        if let Some(file) = self.file_mut() {
            file.after_save = Some(AfterSave::View(path));
        }
        self.close_active(window, cx);
    }

    // --- Перегляд ------------------------------------------------------------

    /// Прокрутка переглядача: відрендерений Markdown і редактор read-only.
    /// `false` — екран інший.
    pub(crate) fn view_scroll(
        &mut self,
        how: crate::markdown_view::MarkdownScroll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::markdown_view::MarkdownScroll;
        if self.markdown_scroll(how, cx) {
            return true;
        }
        // Вікно файла: числа рядка стану просить перша дія людини (FO-2.6).
        let id = self.active_screen();
        if let Some(win) = self.file().and_then(|file| file.window.as_deref()) {
            // Ctrl+Home / Ctrl+End — на початок і кінець файла через вікно
            // (FO-4.2, FO-4.5).
            let jump = match how {
                MarkdownScroll::Top if win.start > 0 => Some(0),
                MarkdownScroll::Bottom if win.end() < win.size => Some(win.size),
                _ => None,
            };
            self.window_base(id, cx);
            self.window_lines(id, cx);
            if let Some(pos) = jump {
                self.window_jump(pos, window, cx);
                return true;
            }
        }
        let found = crate::editsearch::found_style(&self.theme);
        let Some(state) = self.active_source_mut() else {
            return false;
        };
        match how {
            MarkdownScroll::Lines(n) => state.scroll_lines(n as f64, window, cx),
            MarkdownScroll::Pages(n) => {
                let page = (state.page_rows(cx) - 1.).max(1.);
                state.scroll_lines(page * n as f64, window, cx)
            }
            MarkdownScroll::Top => state.scroll_edge(false, window, cx),
            MarkdownScroll::Bottom => state.scroll_edge(true, window, cx),
        }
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

    /// Ctrl+W у переглядачі-редакторі: перенос рядків лише для нього.
    pub(crate) fn source_wrap(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.active_source_mut() else {
            return false;
        };
        state.view_wrap = !state.view_wrap;
        state.set_wrap(state.view_wrap, cx);
        cx.notify();
        true
    }

    /// Рядок стану переглядача-редактора — як у `mc_viewer`: шлях, рядок і
    /// скільки прочитано.
    pub(crate) fn render_source(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(state) = self.active_source() else {
            return div().into_any_element();
        };
        let columns = self.metrics.columns_in(window.viewport_size().width);
        let status = state.status(window, cx);
        let right = match self.file().and_then(|file| file.window.as_deref()) {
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
                // Вигляд з тексту репліки (FO-8.2): номери — файла, тобто
                // репліки, а не шматка, що в нього лежить.
                let (top_line, lines) = match self.file().and_then(|file| Some((file.view_stage.as_ref()?.replica_row()?, file.editor()?))) {
                    Some((from_row, editor)) => (status.top_line + from_row, editor.line_count(cx)),
                    None => (status.top_line, status.lines),
                };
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
            Some(file) => match file.window.as_deref() {
                Some(win) => win.modified,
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
        let editor_line = self.metrics.line_height.round();
        let rows = self.editor_rows(window);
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
                    .h(editor_line * rows as f32)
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
                    // Перенос у переглядачі — по словах, без гачків (DR-061).
                    .child(state.editor.clone()),
            )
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
