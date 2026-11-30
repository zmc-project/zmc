//! Вікно файла (SPEC instant-open розділ 2): шматок тексту файла навколо
//! позиції, який Pult тримає в маленькому буфері редактора Zed лише для
//! читання. На ньому стоять F3 тексту за будь-якого розміру й перший етап F4.
//! Межі — зміщення у файлі; текст — байти `[start, end)`, декодовані однією
//! сторінкою вікна. Свого переносу вікно не має: переносник ставить той, хто
//! будує вигляд (FO-9.5).

use gpui::Entity;
use mc_session::ViewFile;
use mc_vfs::VfsPath;
use mc_textfile::chunk::{self, ByteCount};
use mc_textfile::{Charset, fileoffset};

use super::*;

/// Ріст за раз (FO-2.5).
const GROW: u64 = 256 << 10;
/// Запас росту: межа вікна ближче до видимого — читати ще.
const MARGIN: u64 = 64 << 10;
/// Стеля буфера вікна.
const CEILING: usize = 2 << 20;

/// Вікно файла екрана.
pub(crate) struct FileWin {
    pub(crate) file: ViewFile,
    pub(crate) path: VfsPath,
    pub(crate) buffer: Entity<language::Buffer>,
    pub(crate) start: u64,
    /// Байти файла `[start, start + bytes.len())`.
    pub(crate) bytes: Vec<u8>,
    pub(crate) size: u64,
    /// Сторінка вікна; `None` — UTF-8 (FO-2.3).
    pub(crate) charset: Option<Charset>,
    /// `start` посеред рядка: довжина рядка перед ним — знаки й байти файла
    /// (FO-3.2; байти — стовпець запитів lscode, SPEC lscode LC-5.1).
    pub(crate) cut: Option<(u64, u64)>,
    /// Номер рядка файла на `start` (FO-2.6).
    pub(crate) base: Option<u64>,
    /// Рядків у файлі (FO-2.6).
    pub(crate) lines: Option<u64>,
    /// Виділення — зміщеннями у файлі (FO-4.3): вікно росте й обрізається, а в
    /// буфері видно лише ту частину, що в ньому лежить.
    pub(crate) selection: Option<std::ops::Range<u64>>,
    /// Документ файла має незбережене — «M» вигляду над знімком буфера іншого
    /// вікна (FO-2.7): буфер вікна сам не змінений ніколи.
    pub(crate) modified: bool,
    /// Частина виділення, яку вікно саме поклало в буфер: позначка, що
    /// від неї не відрізняється, — не дія людини, і виділення лишається.
    shown: Option<std::ops::Range<usize>>,
    growing: bool,
    /// У той бік шматок не декодується сторінкою вікна: росту нема (FO-2.5).
    stuck_up: bool,
    stuck_down: bool,
}

impl FileWin {
    /// Підвантаження тексту вікна в буфер — читання файла, а не правка:
    /// єдиний шлях, яким вікно міняє свій буфер. В історію Ctrl+Z не йде;
    /// точку збереження редакторів зсуває `McShell::window_load`.
    fn load_edit<S: Into<std::sync::Arc<str>>>(&self, range: std::ops::Range<usize>, text: S, cx: &mut Context<McShell>) {
        self.buffer.update(cx, |buffer, cx| {
            buffer.finalize_last_transaction();
            buffer.start_transaction();
            buffer.edit([(range, text)], None, cx);
            if let Some(transaction) = buffer.end_transaction(cx) {
                buffer.forget_transaction(transaction);
            }
        });
    }

    pub(crate) fn end(&self) -> u64 {
        self.start + self.bytes.len() as u64
    }

    /// Зміщення у файлі точки буфера (FO-3.2).
    pub(crate) fn offset_of(&self, row: u32, col: usize) -> u64 {
        self.start + fileoffset::offset_of_point(&self.bytes, self.charset.as_ref(), row, col) as u64
    }

    /// Точка буфера зміщення у файлі; поза вікном — `None`.
    pub(crate) fn point_of(&self, offset: u64) -> Option<(u32, usize)> {
        (offset >= self.start && offset <= self.end()).then(|| fileoffset::point_of_offset(&self.bytes, self.charset.as_ref(), (offset - self.start) as usize))
    }

    /// Зміщення у файлі байта буфера.
    pub(crate) fn file_of_buffer(&self, offset: usize, cx: &gpui::App) -> u64 {
        let snapshot = self.buffer.read(cx).snapshot();
        let point = snapshot.offset_to_point(offset.min(snapshot.len()));
        self.offset_of(point.row, point.column as usize)
    }

    /// Байт буфера зміщення у файлі; поза вікном — `None`.
    pub(crate) fn buffer_of_file(&self, offset: u64, cx: &gpui::App) -> Option<usize> {
        let (row, col) = self.point_of(offset)?;
        let snapshot = self.buffer.read(cx).snapshot();
        Some(snapshot.point_to_offset(language::Point::new(row, col as u32)))
    }

    fn count(&self) -> ByteCount {
        if self.charset.is_some() { ByteCount::SingleByte } else { ByteCount::Utf8 }
    }
}

/// Байти вікна — текстом буфера: сторінкою вікна, переноси — `\n`. Перший
/// рядок, що починається посеред рядка файла, — пробілами замість табуляції
/// (FO-2.2). `None` — у UTF-8 не складається.
pub(crate) fn window_text(bytes: &[u8], charset: Option<&Charset>, cut: bool) -> Option<String> {
    let mut text = match charset {
        Some(charset) => charset.decode(bytes),
        None => std::str::from_utf8(bytes).ok()?.to_string(),
    };
    text::LineEnding::normalize(&mut text);
    if cut {
        let first = text.find('\n').unwrap_or(text.len());
        let line = text.get(..first).unwrap_or_default();
        if line.contains('\t') {
            let line = line.replace('\t', " ");
            text.replace_range(..first, &line);
        }
    }
    Some(text)
}

/// Кінець прочитаного не стоїть між `\r` і `\n` і не ріже знак UTF-8
/// (FO-2.2): обрізаний хвіст відкидається, якщо файл далі є.
fn clean_tail(mut bytes: Vec<u8>, at_eof: bool) -> Vec<u8> {
    if at_eof {
        return bytes;
    }
    bytes.truncate(chunk::complete_utf8_len(&bytes));
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    bytes
}

/// Початок першого рядка в `bytes`, що стоять перед `start` (FO-2.5): позиція
/// після останнього переносу, а з початку файла — нуль.
fn first_line_start(bytes: &[u8], from_file_start: bool) -> Option<usize> {
    if from_file_start {
        return Some(0);
    }
    bytes.iter().enumerate().position(|(i, b)| *b == b'\n' || *b == b'\r' && bytes.get(i + 1) != Some(&b'\n')).map(|i| i + 1)
}

impl McShell {
    /// Перше вікно навколо `pos` (FO-2.4): з першої сторінки, якщо позиція в
    /// ній, інакше — одним викликом `window`. Готове — редактор над буфером
    /// вікна стає на місце через `place`; `edit` — перший етап F4 (переносник
    /// редактора) і, може, каретка `filepos`: зміщення початку її рядка й
    /// знакомісце; `None` — вигляд F3 (переносник перегляду).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_window(&mut self, path: VfsPath, file: ViewFile, probe: mc_session::Probe, pos: u64, edit: Option<Option<(u64, i64)>>, place: view::Place, window: &mut Window, cx: &mut Context<Self>) {
        let (caret, edit) = (edit.flatten(), edit.is_some());
        let fallback = mc_editor::Charset::named(&self.fallback_codepage());
        let wrap = self.conf.config().editor.wrap;
        let first_line = String::from_utf8_lossy(probe.head.split(|b| *b == b'\n').next().unwrap_or_default()).into_owned();
        let size = probe.size;
        let pos = pos.min(size);
        // Позиція в першій сторінці — перший кадр з неї (FO-2.4).
        let head = (pos < probe.head.len() as u64).then(|| {
            let at_eof = probe.head.len() as u64 >= size;
            clean_tail(probe.head.clone(), at_eof)
        });
        let read = head.is_none().then(|| file.window(pos, 64 << 10));
        let probe_copy = probe.clone();
        let load_path = path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let first = match (head, read) {
                (Some(head), _) => Ok(mc_session::FileWindow { start: 0, end: head.len() as u64, utf8: std::str::from_utf8(&head).is_ok(), data: head, ..Default::default() }),
                (None, Some(read)) => read.await,
                (None, None) => return,
            };
            let first = match first {
                Ok(first) => first,
                Err(err) => {
                    this.update(cx, |this, cx| this.view_open_error(&load_path, err, cx)).ok();
                    return;
                }
            };
            let mut data = first.data;
            if first.end < size && data.last() == Some(&b'\r') {
                data.pop();
            }
            // Сторінка: посеред рядка — від Opsbox, інакше — з тексту вікна
            // (FO-2.3).
            let utf8 = if first.cut { first.utf8 } else { std::str::from_utf8(&data).is_ok() };
            // F3: вікно з поламаним UTF-8 — `mc_viewer` з того самого місця
            // (FO-2.3, FO-5.2); F4 бере запасну сторінку.
            if !utf8 && !edit {
                this.update_in(cx, |this, window, cx| this.place_text_view(path, file, probe_copy, pos, place, window, cx)).ok();
                return;
            }
            let charset = if utf8 { None } else { fallback.clone() };
            // Не декодується (нема запасної сторінки) — відкриття скінчилось
            // без екрана: набір наперед кидається разом із `place` (FO-6.3).
            let Some(text) = window_text(&data, charset.as_ref(), first.cut) else {
                return;
            };
            let Ok(loaded) = this.update(cx, |_, cx| mc_editor::McEditor::load_window(&crate::views::name_of(&path), text, first_line, cx)) else {
                return;
            };
            let Ok(loaded) = loaded.await else {
                return;
            };
            // Ширина переносу — до першого показу (FO-9.1), і на екран вікно
            // стає лише перенесеним (FO-9.2): доти лишається попередній кадр.
            let Ok((state, buffer, wait)) = this.update_in(cx, |this, window, cx| {
                let mut state = mc_editor::McEditor::open_loaded(loaded, window, cx);
                let buffer = state.buffer_entity(cx);
                state.set_read_only(cx);
                if edit {
                    // Як поставить `attach_editor`: та сама ширина — без
                    // нового переносу на показі.
                    this.setup_editor(&mut state, window, cx);
                } else {
                    this.make_window_view(&mut state, wrap, cx);
                    state.prepare(window.viewport_size().width, this.editor_rows(window), window, cx);
                }
                let wait = state.wrap_done(cx);
                (state, buffer, wait)
            }) else {
                return;
            };
            let Some(buffer) = buffer else { return };
            wait.await;
            this.update_in(cx, |this, window, cx| {
                let state = state;
                let win = FileWin {
                    file,
                    path,
                    buffer,
                    start: first.start,
                    bytes: data,
                    size,
                    charset,
                    cut: first.cut.then_some((first.chars, first.bytes)),
                    base: (first.start == 0).then_some(0),
                    lines: None,
                    selection: None,
                    modified: false,
                    shown: None,
                    growing: false,
                    stuck_up: false,
                    stuck_down: false,
                };
                state.set_line_number_base(win.base, cx);
                if let Some((row, col)) = win.point_of(pos) {
                    // Каретка `filepos` у вікні: верх — `pos`, каретка — свій
                    // рядок і знакомісце, у межах екрана, як `place_editor`.
                    let caret = caret.and_then(|(offset, column)| win.point_of(offset).map(|(caret_row, _)| (caret_row, column)));
                    match (edit, caret) {
                        (true, Some((caret_row, column))) => {
                            let rows = state.page_rows(cx).floor() as u32;
                            let top = if caret_row < row {
                                caret_row
                            } else if rows > 1 && caret_row >= row + rows {
                                caret_row + 1 - rows
                            } else {
                                row
                            };
                            state.show_line_at_top(top, window, cx);
                            state.place_caret_screen(caret_row, mc_text::column::ScreenCol::new(column.max(0) as usize), window, cx);
                        }
                        (true, None) => {
                            let text = state.line_text(row, cx);
                            let column = mc_textfile::column::CharCol::new(text.char_indices().take_while(|(i, _)| *i < col).count());
                            state.goto_pos(mc_textfile::column::TextPos { row, column }, window, cx);
                            state.show_line_at_top(row, window, cx);
                        }
                        (false, _) => state.show_line_at_top(row, window, cx),
                    }
                }
                let Some(id) = place(this, FileView::Source(Box::new(state)), None, window, cx) else { return };
                if let Some(screen) = this.file_by_id_mut(id) {
                    screen.window = Some(Box::new(win));
                }
                if let Some((pending, then)) = this.window_after_place.take()
                    && pending == id
                {
                    then(this, id, window, cx);
                }
                // F4: `base` — одразу (номери рядків, підміна, FO-2.6).
                if edit {
                    this.window_base(id, cx);
                }
                this.editor_observed(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Знайдене в файлі (FO-4.2): у вікні — рядок збігу першим і збіг
    /// позначено; поза вікном — нове вікно навколо збігу (FO-4.5), і тоді
    /// так само.
    pub(crate) fn window_show_hit(&mut self, hit: std::ops::Range<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let found = crate::editsearch::found_style(&self.theme);
        let id = self.active_screen();
        let show = move |this: &mut McShell, id: u64, window: &mut Window, cx: &mut Context<McShell>| -> bool {
            let Some(screen) = this.file_by_id_mut(id) else { return false };
            let Some(win) = screen.window.as_deref() else { return false };
            let (Some(start), Some(end)) = (win.buffer_of_file(hit.start, cx), win.buffer_of_file(hit.end, cx)) else {
                return false;
            };
            let state = match screen.mode() {
                crate::views::FileMode::Edit => screen.editor.as_deref_mut(),
                _ => match screen.view.as_mut() {
                    Some(FileView::Source(state)) => Some(&mut **state),
                    _ => None,
                },
            };
            let Some(state) = state else { return false };
            state.view_search_start = start + 1;
            let line = mc_editor::marks::row_of(&state.text(cx), start) as u32;
            state.show_line_at_top(line, window, cx);
            state.show_found(Some(start..end), found, cx);
            true
        };
        if show(self, id, window, cx) {
            return;
        }
        self.window_jump_then(hit.start, Some(Box::new(move |this, id, window, cx| {
            show(this, id, window, cx);
        })), window, cx);
    }

    /// Перехід на рядок у вікні файла (FO-4.2): початок рядка — від Opsbox
    /// (`lineOffset`); від кінця — ще й рядків у файлі (`lines`).
    pub(crate) fn window_goto(&mut self, goto: crate::goto::Goto, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.active_screen_target();
        let Some(win) = self.file().and_then(|screen| screen.window.as_deref()) else { return };
        let file = win.file.clone();
        let known = win.lines;
        let lines = known.is_none().then(|| file.lines());
        cx.spawn_in(window, async move |this, cx| {
            let lines = match (known, lines) {
                (Some(lines), _) => lines,
                (None, Some(asked)) => asked.await.unwrap_or(1),
                (None, None) => 1,
            };
            let Some(line) = goto.line_in(lines.saturating_sub(1)) else { return };
            let Ok(offset) = file.line_offset(line).await else { return };
            this.update_in(cx, |this, window, cx| {
                if !this.still(&target) {
                    return;
                }
                let id = this.active_screen();
                let show = move |this: &mut McShell, id: u64, window: &mut Window, cx: &mut Context<McShell>| {
                    let Some(screen) = this.file_by_id_mut(id) else { return };
                    let Some(win) = screen.window.as_deref_mut() else { return };
                    win.lines = win.lines.or(Some(lines));
                    let Some((row, _)) = win.point_of(offset) else { return };
                    let edit = screen.mode() == crate::views::FileMode::Edit;
                    let state = if edit { screen.editor.as_deref() } else {
                        match screen.view.as_ref() {
                            Some(FileView::Source(state)) => Some(&**state),
                            _ => None,
                        }
                    };
                    if let Some(state) = state {
                        state.goto_line(row + 1, window, cx);
                    }
                };
                let inside = this.file().and_then(|screen| screen.window.as_deref()).is_some_and(|win| win.point_of(offset).is_some() && offset < win.end());
                if inside {
                    show(this, id, window, cx);
                } else {
                    this.window_jump_then(offset, Some(Box::new(show)), window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn window_jump(&mut self, pos: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.window_jump_then(pos, None, window, cx);
    }

    /// Перехід поза вікно (FO-4.5): нове вікно навколо `pos` стає замість
    /// старого одним кадром, коли текст прочитано й перенесено; до того —
    /// старий вигляд. `pos` = розмір файла — низ файла.
    pub(crate) fn window_jump_then(&mut self, pos: u64, then: Option<Then>, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.active_screen_target();
        // Виділення зміщеннями у файлі переходить у нове вікно (FO-4.3).
        let active = self.active_screen();
        self.window_selection_capture(active, cx);
        let selection = self.file_by_id(active).and_then(|screen| screen.window.as_deref()).and_then(|win| win.selection.clone());
        let Some(screen) = self.file() else { return };
        let Some(win) = screen.window.as_deref() else { return };
        let edit = screen.mode() == crate::views::FileMode::Edit;
        let (file, path, size) = (win.file.clone(), win.path.clone(), win.size);
        let head = std::cmp::min(size, mc_viewer::PAGE);
        let read = file.read(0, head);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(head) = read.await else { return };
            this.update_in(cx, |this, window, cx| {
                let probe = mc_session::Probe { size, head, whole: false, mtime: 0, missing: false };
                let place = view::set_place(target);
                let to_end = pos >= size;
                let place: view::Place = Box::new(move |this, view, file, window, cx| {
                    let id = place(this, view, file, window, cx)?;
                    if to_end && let Some(FileView::Source(state)) = this.file_by_id_mut(id).and_then(|screen| screen.view.as_mut()) {
                        state.scroll_edge(true, window, cx);
                    }
                    Some(id)
                });
                // Нове вікно стає на екран після `place`: виділення — йому, далі
                // продовження переходу.
                let then: Then = Box::new(move |this, id, window, cx| {
                    if let Some(win) = this.file_by_id_mut(id).and_then(|screen| screen.window.as_deref_mut()) {
                        win.selection = selection;
                    }
                    this.window_selection_apply(id, cx);
                    if let Some(then) = then {
                        then(this, id, window, cx);
                    }
                });
                let place: view::Place = Box::new(move |this, view, file, window, cx| {
                    let id = place(this, view, file, window, cx)?;
                    this.window_after_place = Some((id, then));
                    Some(id)
                });
                this.open_window(path, file, probe, pos, edit.then_some(None), place, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// HEX (Shift+F4) чи Format (F9) у вигляді вікна (FO-4.8): `mc_viewer`
    /// над тим самим `ViewFile` з тим самим зміщенням верху; вигляд вікна
    /// чекає повернення. `false` — це не вигляд вікна.
    pub(crate) fn window_to_viewer(&mut self, hex: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(screen) = self.file() else { return false };
        if screen.mode() != crate::views::FileMode::View {
            return false;
        }
        let (Some(win), Some(FileView::Source(state))) = (screen.window.as_deref(), screen.view.as_ref()) else {
            return false;
        };
        let ((row, col), _) = state.visible_points(cx);
        let top = win.offset_of(row, col as usize);
        let (file, size, path) = (win.file.clone(), win.size, win.path.clone());
        let head = file.read(0, std::cmp::min(size, mc_viewer::PAGE));
        let target = self.active_screen_target();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(head) = head.await else { return };
            this.update_in(cx, |this, window, cx| {
                if !this.still(&target) {
                    return;
                }
                let mut viewer = mc_viewer::Viewer::new(crate::views::name_of(&path), size, head, false);
                if hex {
                    viewer.toggle_mode();
                } else {
                    viewer.toggle_nroff();
                }
                let id = viewer.id;
                let source = this.view_source(id, file);
                let Some(screen) = this.file_mut() else { return };
                screen.source = Some(source);
                let old = screen.view.replace(FileView::Text(Box::new(viewer)));
                screen.window_view = old;
                this.viewer_step(move |viewer| viewer.goto_offset(top), cx);
                this.focus_active(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        true
    }

    /// `mc_viewer` після HEX чи Format вигляду вікна знову звичайний текст —
    /// назад у вигляд вікна з того самого зміщення (FO-4.8).
    pub(crate) fn viewer_back_to_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(screen) = self.file_mut() else { return };
        let plain = matches!(screen.view.as_ref(), Some(FileView::Text(viewer)) if viewer.mode == mc_viewer::Mode::Ascii && !viewer.nroff);
        if !plain || screen.window_view.is_none() {
            return;
        }
        let top = match screen.view.as_ref() {
            Some(FileView::Text(viewer)) => viewer.top,
            _ => 0,
        };
        screen.view = screen.window_view.take();
        screen.source = None;
        self.focus_active(window, cx);
        let inside = self.file().and_then(|screen| screen.window.as_deref()).and_then(|win| win.buffer_of_file(top, cx));
        match inside {
            Some(offset) => {
                if let Some(FileView::Source(state)) = self.file_mut().and_then(|screen| screen.view.as_mut()) {
                    let line = mc_editor::marks::row_of(&state.text(cx), offset) as u32;
                    state.show_line_at_top(line, window, cx);
                }
            }
            None => self.window_jump(top, window, cx),
        }
        cx.notify();
    }

    /// Вигляд F3 над вікном: лише для читання, переносник перегляду
    /// (FO-4.2, FO-9.5), рядок стану — наш.
    pub(super) fn make_window_view(&self, state: &mut mc_editor::McEditor, wrap: bool, cx: &mut Context<Self>) {
        state.set_read_only(cx);
        state.set_reader_wrap(cx);
        state.set_wrap(wrap, cx);
        state.view_wrap = wrap;
        cx.observe(&state.editor, |this, _, cx| this.window_tick(cx)).detach();
    }

    /// `base` вікна екрана `id` — `lineOf(start)` (FO-2.6).
    pub(crate) fn window_base(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(win) = self.file_by_id(id).and_then(|screen| screen.window.as_deref()) else { return };
        if win.base.is_some() {
            return;
        }
        let (file, start) = (win.file.clone(), win.start);
        let asked = file.line_of(start);
        cx.spawn(async move |this, cx| {
            let Ok(line) = asked.await else { return };
            this.update(cx, |this, cx| {
                let Some(win) = this.file_by_id_mut(id).and_then(|screen| screen.window.as_deref_mut()) else { return };
                // Вікно, поки йшла відповідь, виросло згори чи обрізалось:
                // відповідь — про старий початок, питати про новий. Інакше
                // `base` не буде ніколи, а з ним — номерів і підміни.
                if win.start != start {
                    this.window_base(id, cx);
                    return;
                }
                win.base = Some(line);
                this.window_numbers(id, cx);
                // Готова репліка з чергою чекала `base` (FO-7.3).
                this.with_window(move |this, window, cx| this.stage_settle(id, window, cx), cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Номери рядків редакторів вікна екрана `id` — від `base` (FO-7.6):
    /// невідомий — смуга порожня.
    pub(crate) fn window_numbers(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(screen) = self.file_by_id_mut(id) else { return };
        let Some(base) = screen.window.as_deref().map(|win| win.base) else { return };
        for editor in screen.zed_editors_mut() {
            editor.set_line_number_base(base, cx);
        }
    }

    /// Рядків у файлі вікна екрана `id` — `lines()` (FO-2.6).
    pub(crate) fn window_lines(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(win) = self.file_by_id(id).and_then(|screen| screen.window.as_deref()) else { return };
        if win.lines.is_some() {
            return;
        }
        let asked = win.file.lines();
        cx.spawn(async move |this, cx| {
            let Ok(lines) = asked.await else { return };
            this.update(cx, |this, _| {
                if let Some(win) = this.file_by_id_mut(id).and_then(|screen| screen.window.as_deref_mut()) {
                    win.lines = Some(lines);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Ріст і обрізання вікна активного екрана (FO-2.5): межа ближче за
    /// запас до видимого — читати ще у той бік.
    pub(crate) fn window_tick(&mut self, cx: &mut Context<Self>) {
        self.editor_observed(cx);
        let id = self.active_screen();
        let Some(screen) = self.file_by_id(id) else { return };
        let Some(win) = screen.window.as_deref() else { return };
        if win.growing {
            return;
        }
        let state = match screen.mode() {
            crate::views::FileMode::Edit => screen.editor.as_deref(),
            _ => match screen.view.as_ref() {
                Some(FileView::Source(state)) => Some(&**state),
                _ => None,
            },
        };
        let Some(state) = state else { return };
        let ((top_row, top_col), (bottom_row, bottom_col)) = state.visible_points(cx);
        let top_offset = win.offset_of(top_row, top_col as usize);
        let bottom_offset = win.offset_of(bottom_row, bottom_col as usize);
        if win.start > 0 && !win.stuck_up && top_offset < win.start + MARGIN {
            self.window_grow(id, true, cx);
        } else if win.end() < win.size && !win.stuck_down && bottom_offset + MARGIN > win.end() {
            self.window_grow(id, false, cx);
        }
    }

    /// Підвантаження вікна екрана `id` (FO-2.5): буфер міняється, а «змінено»
    /// — ні. Редактор, що був без правок, лишається без правок: його точка
    /// збереження йде за підвантаженим; правки людини, якщо вони є, лишаються
    /// правками.
    fn window_load(&mut self, id: u64, cx: &mut Context<Self>, load: impl FnOnce(&mut FileWin, &mut Context<Self>)) {
        // Виділення — у зміщення файла до того, як вікно зсуне буфер.
        self.window_selection_capture(id, cx);
        let Some(screen) = self.file_by_id_mut(id) else { return };
        let clean: Vec<bool> = screen.zed_editors_mut().map(|editor| !editor.is_dirty(cx)).collect();
        let Some(win) = screen.window.as_deref_mut() else { return };
        load(win, cx);
        for (editor, clean) in screen.zed_editors_mut().zip(clean) {
            if clean {
                editor.mark_saved(cx);
            }
        }
        // Ріст згори й обрізання зсувають `base`.
        self.window_numbers(id, cx);
        self.window_selection_apply(id, cx);
    }

    /// Виділення редактора, що показує вікно, — у зміщення файла (FO-4.3).
    /// Межа виділення на краю буфера, за яким вікно вже обрізало частину
    /// виділення, лишається своєю, а не краєм вікна.
    pub(crate) fn window_selection_capture(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(screen) = self.file_by_id_mut(id) else { return };
        let mode = screen.mode();
        let Some(win) = screen.window.as_deref() else { return };
        let state = match mode {
            crate::views::FileMode::Edit => screen.editor.as_deref(),
            crate::views::FileMode::View => match screen.view.as_ref() {
                Some(FileView::Source(state)) => Some(&**state),
                _ => None,
            },
        };
        let Some(state) = state else { return };
        let len = win.buffer.read(cx).len();
        let marked = state.stream_mark(cx);
        if marked == win.shown {
            return;
        }
        let old = win.selection.clone();
        let selection = marked.clone().map(|range| {
            let mut start = win.file_of_buffer(range.start, cx);
            let mut end = win.file_of_buffer(range.end, cx);
            if let Some(old) = &old {
                if range.start == 0 && old.start < win.start {
                    start = old.start;
                }
                if range.end == len && old.end > win.end() {
                    end = old.end;
                }
            }
            start..end
        });
        if let Some(win) = self.file_by_id_mut(id).and_then(|screen| screen.window.as_deref_mut()) {
            win.selection = selection;
            win.shown = marked;
        }
    }

    /// Видима частина виділення — у буфер вікна (FO-4.3).
    fn window_selection_apply(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(screen) = self.file_by_id_mut(id) else { return };
        let Some(win) = screen.window.as_deref() else { return };
        let Some(selection) = win.selection.clone() else { return };
        let (start, end) = (selection.start.clamp(win.start, win.end()), selection.end.clamp(win.start, win.end()));
        let shown = match (win.buffer_of_file(start, cx), win.buffer_of_file(end, cx)) {
            (Some(start), Some(end)) if start < end => Some(start..end),
            _ => None,
        };
        let buffer = win.buffer.clone();
        for editor in screen.zed_editors_mut() {
            if editor.buffer_entity(cx).as_ref() == Some(&buffer) {
                editor.set_stream_mark(shown.clone(), cx);
            }
        }
        if let Some(win) = screen.window.as_deref_mut() {
            win.shown = shown;
        }
    }

    /// Ctrl+Insert у вигляді вікна (FO-4.3): виділення — з файла через
    /// `ViewFile.read`, а не з буфера, де видно лише його частину; понад поріг
    /// — питання. `false` — у вікна виділення нема.
    pub(crate) fn window_store(&mut self, cx: &mut Context<Self>) -> bool {
        let id = self.active_screen();
        if self.file_by_id(id).is_none_or(|screen| screen.window.is_none() || screen.mode() != crate::views::FileMode::View) {
            return false;
        }
        self.window_selection_capture(id, cx);
        let Some(selection) = self.file_by_id(id).and_then(|screen| screen.window.as_deref()).and_then(|win| win.selection.clone()) else {
            return false;
        };
        if selection.end - selection.start > self.edit_threshold() {
            self.modals.show(
                crate::query::QueryDialog::new("Warning", "Selection is too large.\nCopy it anyway?".into(), &["&Yes", "&No"], 0, false, move |this, answer, _, cx| {
                    if answer == Some(0) {
                        this.window_copy(id, selection.clone(), cx);
                    }
                })
                .boxed(),
            );
            cx.notify();
            return true;
        }
        self.window_copy(id, selection, cx);
        true
    }

    /// Діапазон файла — у буфер обміну, текстом за сторінкою вікна (FO-2.3).
    fn window_copy(&mut self, id: u64, range: std::ops::Range<u64>, cx: &mut Context<Self>) {
        let Some(win) = self.file_by_id(id).and_then(|screen| screen.window.as_deref()) else { return };
        let read = win.file.read(range.start, range.end - range.start);
        let charset = win.charset.clone();
        cx.spawn(async move |this, cx| {
            let bytes = match read.await {
                Ok(bytes) => bytes,
                Err(err) => {
                    this.update(cx, |this, cx| {
                        this.modals.message("Copy", err.to_string());
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            let text = window_text(&bytes, charset.as_ref(), false).unwrap_or_else(|| String::from_utf8_lossy(&bytes).replace("\r\n", "\n"));
            this.update(cx, |_, cx| mc_clipboard::write_text(text, cx)).ok();
        })
        .detach();
    }

    fn window_grow(&mut self, id: u64, up: bool, cx: &mut Context<Self>) {
        let Some(win) = self.file_by_id_mut(id).and_then(|screen| screen.window.as_deref_mut()) else { return };
        win.growing = true;
        let (from, len) = if up {
            let from = win.start.saturating_sub(GROW);
            (from, win.start - from)
        } else {
            (win.end(), GROW.min(win.size - win.end()))
        };
        let read = win.file.read(from, len);
        let (start, end) = (win.start, win.end());
        cx.spawn(async move |this, cx| {
            let read = read.await;
            this.update(cx, |this, cx| {
                this.window_load(id, cx, |win, cx| {
                    win.growing = false;
                    if win.start != start || win.end() != end {
                        return;
                    }
                    let Ok(bytes) = read else { return };
                    if up {
                        window_prepend(win, from, bytes, cx);
                    } else {
                        window_append(win, bytes, cx);
                    }
                    window_trim(win, up, cx);
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// Доклеїти прочитане знизу (FO-2.5): кінець — на межі знака, не між `\r` і
/// `\n`; що сторінкою вікна не декодується — не доклеюється.
fn window_append(win: &mut FileWin, bytes: Vec<u8>, cx: &mut Context<McShell>) {
    let at_eof = win.end() + bytes.len() as u64 >= win.size;
    let bytes = clean_tail(bytes, at_eof);
    let Some(text) = window_text(&bytes, win.charset.as_ref(), false) else {
        win.stuck_down = true;
        return;
    };
    let end = win.buffer.read(cx).len();
    win.load_edit(end..end, text, cx);
    win.bytes.extend_from_slice(&bytes);
}

/// Доклеїти прочитане згори (FO-2.5): від першого початку рядка в
/// прочитаному; без нього — лише цілі шматки розрізаного рядка, ліком назад
/// від `start`.
fn window_prepend(win: &mut FileWin, from: u64, bytes: Vec<u8>, cx: &mut Context<McShell>) {
    let (glue_at, still_cut) = match first_line_start(&bytes, from == 0) {
        Some(at) => (at, None),
        None => {
            // Посеред рядка: прочитане може починатися посеред знака.
            let skip = if win.charset.is_none() { bytes.iter().take_while(|b| **b & 0xC0 == 0x80).count() } else { 0 };
            let Some(text) = window_text(&bytes[skip..], win.charset.as_ref(), false) else {
                win.stuck_up = true;
                return;
            };
            let Some(&earliest) = chunk::chunk_starts_back(&text).last() else {
                win.stuck_up = true;
                return;
            };
            // Байт файла, з якого починається знак `earliest` тексту.
            let in_bytes = skip + fileoffset::offset_of_point(&bytes[skip..], win.charset.as_ref(), 0, earliest);
            let glued = &bytes[in_bytes..];
            let chars = chunk::chars(win.count(), glued);
            let cut = win.cut.map(|(c, b)| (c.saturating_sub(chars), b.saturating_sub(glued.len() as u64)));
            (in_bytes, Some(cut))
        }
    };
    let glued = bytes[glue_at..].to_vec();
    let cut_line = still_cut.is_some();
    let Some(text) = window_text(&glued, win.charset.as_ref(), cut_line) else {
        win.stuck_up = true;
        return;
    };
    let breaks = text.matches('\n').count() as u64;
    win.load_edit(0..0, text, cx);
    win.start = from + glue_at as u64;
    let mut joined = glued;
    joined.extend_from_slice(&win.bytes);
    win.bytes = joined;
    win.base = win.base.map(|base| base.saturating_sub(breaks));
    win.cut = still_cut.flatten();
}

/// Буфер понад стелю обрізається з протилежного від росту боку: згори — на
/// початку рядка чи межі шматка, знизу — на початку рядка чи межі знака.
fn window_trim(win: &mut FileWin, grew_up: bool, cx: &mut Context<McShell>) {
    let excess = win.bytes.len().saturating_sub(CEILING);
    if excess == 0 {
        return;
    }
    if grew_up {
        // Знизу: від першого переносу після межі, що лишається.
        let keep = win.bytes.len() - excess;
        let at = win.bytes[keep..].iter().position(|b| *b == b'\n').map_or(keep, |i| keep + i + 1);
        let at = at.min(chunk::complete_utf8_len(&win.bytes[..at]));
        let (row, col) = fileoffset::point_of_offset(&win.bytes, win.charset.as_ref(), at);
        let snapshot = win.buffer.read(cx).snapshot();
        let from = snapshot.point_to_offset(language::Point::new(row, col as u32));
        let end = snapshot.len();
        win.load_edit(from..end, "", cx);
        win.bytes.truncate(at);
        win.stuck_down = false;
        return;
    }
    // Згори: на початку рядка після надлишку; посеред довгого рядка — на межі
    // шматка першого рядка буфера.
    let line_start = win.bytes[excess..].iter().position(|b| *b == b'\n').map(|i| excess + i + 1);
    let (at, cut) = match line_start {
        Some(at) => (at, None),
        None => {
            let first: String = win.buffer.read(cx).snapshot().text_for_range(0..win.buffer.read(cx).len()).collect::<String>().lines().next().unwrap_or_default().to_string();
            let Some(&cut_text) = chunk::chunk_starts(&first).iter().find(|cut| fileoffset::offset_of_point(&win.bytes, win.charset.as_ref(), 0, **cut) >= excess) else {
                return;
            };
            let at = fileoffset::offset_of_point(&win.bytes, win.charset.as_ref(), 0, cut_text);
            let chars = chunk::chars(win.count(), &win.bytes[..at]);
            let (c, b) = win.cut.unwrap_or((0, 0));
            (at, Some((c + chars, b + at as u64)))
        }
    };
    let (row, col) = fileoffset::point_of_offset(&win.bytes, win.charset.as_ref(), at);
    let snapshot = win.buffer.read(cx).snapshot();
    let to = snapshot.point_to_offset(language::Point::new(row, col as u32));
    let breaks = row as u64;
    win.load_edit(0..to, "", cx);
    win.bytes.drain(..at);
    win.start += at as u64;
    win.base = win.base.map(|base| base + breaks);
    if cut.is_some() {
        win.cut = cut;
    } else if line_start.is_some() {
        win.cut = None;
    }
    win.stuck_up = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn текст_вікна_посеред_рядка_без_табуляції() {
        assert_eq!(window_text(b"a\tb\nc\td", None, true).as_deref(), Some("a b\nc\td"));
        assert_eq!(window_text(b"a\r\nb\rc", None, false).as_deref(), Some("a\nb\nc"));
        assert_eq!(window_text(b"\xff", None, false), None);
    }

    #[test]
    fn хвіст_прочитаного() {
        assert_eq!(clean_tail("аб".as_bytes()[..3].to_vec(), false), "а".as_bytes());
        assert_eq!(clean_tail(b"x\r".to_vec(), false), b"x");
        assert_eq!(clean_tail(b"x\r".to_vec(), true), b"x\r");
    }

    #[test]
    fn початок_рядка_в_прочитаному() {
        assert_eq!(first_line_start(b"abc\ndef", false), Some(4));
        assert_eq!(first_line_start(b"abc\r\ndef", false), Some(5));
        assert_eq!(first_line_start(b"abc", false), None);
        assert_eq!(first_line_start(b"abc", true), Some(0));
    }
}
