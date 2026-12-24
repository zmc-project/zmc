//! Редагування (F4): поріг великого файла, позиція, редактор на екран за
//! номером. Один шлях для нового файла, для перегляду того самого файла і
//! для вже відкритого редактора (OP-5.3).

use mc_vfs::DocPlace;

use super::*;

impl McShell {
    /// `do_edit`: вбудований редактор (зовнішнього ZMC не має, DR-052).
    /// Файл понад поріг (`editor_filesize_threshold` MC, 64M) — спершу
    /// запитання, як `check_file_access`: редактор тримає файл цілком.
    pub(super) fn open_edit(&mut self, mut request: OpenRequest, window: &mut Window, cx: &mut Context<Self>) {
        let screen = self.target_screen(&request);
        request.screen = screen;
        let file = screen.and_then(|id| self.file_by_id(id));
        // Картинку редактором не правлять.
        if file.is_some_and(|file| file.editor().is_none() && matches!(file.view(), Some(FileView::Image(_)))) {
            return;
        }
        // F4 з перегляду — з рядка, що був згори (OP-5.3): позиція — з
        // вигляду, однаково для малого й великого файла.
        if request.at.is_none()
            && let Some(top) = file.and_then(|file| self.view_top(file, window, cx))
        {
            request.at = Some(At::Top(top));
        }
        // Поріг «File is too large» (DR-076, SPEC §45.4) — одне місце для
        // всіх способів відкрити редактор: розмір бере Opsbox у самому
        // відкритті пункту (`Entry.open` з `sizeLimit`, PT-5.9).
        self.open_edit_now(request, window, cx);
    }

    /// «File is too large. Open it anyway?» (DR-076): Yes — відкрити без
    /// порогу на тому самому пункті.
    pub(super) fn ask_too_large(&mut self, mut request: OpenRequest, cx: &mut Context<Self>) {
        // Відкриття йде питанням, без екрана: набір наперед кидається, а
        // скасоване Esc питання не ставить (FO-6.2, FO-6.3).
        if !request.typeahead_released() {
            return;
        }
        self.modals.show(crate::query::QueryDialog::new("Warning", format!("File \"{}\" is too large.\nOpen it anyway?", request.path.display()), &["&Yes", "&No"], 0, false, {
            let request = Shared::new(request);
            move |this, answer, window, cx| {
                this.answer_edit_large(answer == Some(0), request, window, cx);
            }
        }).boxed());
        cx.notify();
    }

    /// Верхній рядок вигляду екрана в перегляді. Простий переглядач знає
    /// лише зміщення: рядок з нього рахує вже завантажений буфер, а не
    /// читання файла з початку в потоці інтерфейсу.
    fn view_top(&self, file: &FileScreen, window: &mut Window, cx: &mut Context<Self>) -> Option<Top> {
        // Вигляд вікна: рядок буфера — не рядок файла, тож верх — зміщенням у
        // файлі (FS-1.3, R-125).
        if let (Some(state), Some(win)) = (file.window_editor(), file.win())
            && file.mode() == FileMode::View
        {
            let ((row, col), _) = state.visible_points(cx);
            return Some(Top::Offset(win.offset_of(row, col as usize) as usize));
        }
        match file.shown_view()? {
            FileView::Window { .. } | FileView::StageWindow(_) => None,
            FileView::Whole(state) => Some(Top::Line(state.top_line(window, cx))),
            FileView::Text { viewer, .. } => Some(Top::Offset(viewer.top as usize)),
            FileView::Markdown(view) => Some(Top::Line(view.read(cx).top_line())),
            FileView::Image(_) => None,
        }
    }

    pub(super) fn open_edit_now(&mut self, request: OpenRequest, window: &mut Window, cx: &mut Context<Self>) {
        let screen = request.screen.filter(|id| self.screen_open(*id));
        if let Some(id) = screen {
            self.activate_screen(id);
            // F4 з HEX чи Format над виглядом вікна: спершу назад у вигляд
            // вікна, а позиція запиту — верх переглядача (FS-4.11, R-74).
            // Перший етап стає над вікном, що вже на екрані: верх поза
            // вікном, що чекало, — після переходу (FS-4.8, SS-2.6, R-45).
            if self.file_by_id(id).is_some_and(|file| file.doc_body().is_none() && matches!(file.shown_view(), Some(FileView::Text { back: Some(_), .. }))) {
                self.window_unpark_then(Some(request), window, cx);
                return;
            }
            let Some(file) = self.file_by_id_mut(id) else { return };
            // Документ уже є — він (SB-2.3); вигляд чекає F3, а перехід
            // вигляду вікна, що йшов, редакторові не належить (FQ-3.1).
            let from_view = file.mode() == FileMode::View;
            if file.edit_shown() {
                if from_view {
                    self.note_entry_how(id, mc_session::document::EntryHow::Edit, cx);
                }
                let OpenRequest { at, mark, then, reply, .. } = request;
                self.place_editor(id, at, None, mark, from_view, window, cx);
                self.focus_active(window, cx);
                self.opened(id, then, reply, window, cx);
                cx.notify();
                return;
            }
            // Вигляд вікна: F4 у два етапи (FO-7.1), перший — редактор над тим
            // самим вікном, вигляд лишається (FO-8.4). Вікно над знімком
            // буфера чи текстом репліки порогу не знає: буфер файла вже в
            // таборі (P-6.3, PT-5.9, SB-3.4, R-133).
            if let Some(FileView::Window { win, .. }) = file.shown_view() {
                let size = if win.text.buffered() { 0 } else { win.size };
                if !request.confirmed && self.too_large(size) {
                    self.ask_too_large(request, cx);
                    return;
                }
                self.edit_from_window(id, request, window, cx);
                return;
            }
            // Вигляд над буфером — редактор на тому самому буфері.
            let twin = match file.shown_view() {
                Some(FileView::Whole(state)) => state.twin(false, window, cx),
                _ => None,
            };
            if let Some(mut editor) = twin {
                // Редактор — на екран лише перенесеним (FO-9.2): доти лишається
                // вигляд.
                self.setup_editor(&mut editor, window, cx);
                let wait = editor.wrap_done(cx);
                cx.spawn_in(window, async move |this, cx| {
                    wait.await;
                    this.update_in(cx, |this, window, cx| {
                        if !this.screen_open(id) {
                            return;
                        }
                        let OpenRequest { at, mark, then, reply, .. } = request;
                        let id = this.attach_editor(Some(id), &file_path(this, id), editor, window, cx);
                        // Новий редактор над буфером вигляду — із закладками
                        // екрана (SS-1.1, R-46).
                        if let Some(file) = this.file_by_id_mut(id) {
                            let bookmarks = file.saved_bookmarks.clone();
                            if let Some(editor) = file.editor_mut() {
                                editor.restore_bookmarks(&bookmarks, cx);
                            }
                        }
                        this.place_editor(id, at, None, mark, false, window, cx);
                        this.opened(id, then, reply, window, cx);
                    })
                    .ok();
                })
                .detach();
                return;
            }
        }
        let request = OpenRequest { screen, ..request };
        // Пункт без екрана (після «Yes» на великий файл чи з підхопленої
        // сесії) — тим самим двоетапним шляхом, що F4 з панелі: перегляд і
        // відкриття конвеєром на об'єкті пункту (FS-5.2, R-162).
        if request.screen.is_none() && !request.path.is_unnamed() && request.claim.as_ref().and_then(EntryClaim::key).is_some() {
            self.open_edit_staged_key(request, window, cx);
            return;
        }
        self.load_editor(request, true, window, cx);
    }

    /// F4 з вигляду вікна екрана `id` (FO-7.1, FO-8.4): перший етап —
    /// редактор над буфером того самого вікна, репліка — пунктом екрана.
    fn edit_from_window(&mut self, id: u64, request: OpenRequest, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file_by_id(id) else { return };
        let Some(FileView::Window { editor: view, win, .. }) = file.shown_view() else { return };
        let serial = win.serial();
        // Перший етап — лише для читання, як з панелі (FO-7.1): вставка мишею й
        // IME не йдуть повз чергу в буфер вікна (R-276). Двійник — редактора,
        // а не вигляду: переносник редактора з гачками (FS-4.10, FO-9.5),
        // «лише для читання» переносника не міняє (R-137).
        let Some(mut editor) = view.twin(false, window, cx) else { return };
        editor.set_read_only(cx);
        let key = file.entry_key();
        let limit = if request.confirmed { 0 } else { self.edit_threshold() };
        let replica = self.load_document_unparsed(&request.path, key, &self.fallback_codepage(), limit, cx);
        let token = super::stages::next_stage();
        // Переносник редактора — до показу; на екран лише перенесеним (FO-9.2).
        self.setup_editor(&mut editor, window, cx);
        let wait = editor.wrap_done(cx);
        cx.spawn_in(window, async move |this, cx| {
            wait.await;
            this.update_in(cx, |this, window, cx| {
                // Вигляд вікна, з якого просили, — досі на екрані (SB-2.4).
                let same = this.file_by_id(id).is_some_and(|file| matches!(file.shown_view(), Some(FileView::Window { win, .. }) if win.serial() == serial));
                if !same || !this.stage_over_window(id, editor, token, window, cx) {
                    return;
                }
                // `base` — з відкриттям (FO-2.6): номери смуги й підміна чекають
                // його.
                this.window_numbers(id, cx);
                this.window_base(id, cx);
                let OpenRequest { at, mark, then, reply, .. } = request;
                this.place_editor(id, at, None, mark, false, window, cx);
                this.edit_stage_two_placed(replica, token, window, cx);
                this.opened(id, then, reply, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Пункт без об'єкта (сесії вже нема) — звичайне відкриття.
    pub(super) fn load_editor_now(&mut self, request: OpenRequest, window: &mut Window, cx: &mut Context<Self>) {
        self.load_editor(request, true, window, cx);
    }

    /// Читає файл у редактор (основна копія — документ в Opsbox, P-6.3) і
    /// ставить його на екран запиту чи новий. `use_pos` — каретка з позиції
    /// пункту (`edit_load_position`, PT-5.11), коли запит не каже, де стати.
    fn load_editor(&mut self, request: OpenRequest, use_pos: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Пункт екрана, на який лягає редактор (з перегляду того самого
        // файла), — той самий пункт.
        let screen_key = request.screen.and_then(|id| self.file_by_id(id)).and_then(|file| file.entry_key());
        let key = request.claim.as_ref().and_then(EntryClaim::key).or(screen_key);
        let limit = if request.confirmed { 0 } else { self.edit_threshold() };
        let load = self.load_document(&request.path, key, &self.fallback_codepage(), limit, cx);
        self.editor_loading(request, load, use_pos, window, cx);
    }

    /// Редактор з документа, що читається (`load`), — на екран запиту чи
    /// новий; файл понад поріг — питання (PT-5.9).
    pub(super) fn editor_loading(&mut self, request: OpenRequest, load: gpui::Task<anyhow::Result<crate::doclink::LoadedDoc>>, use_pos: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Редактор просили з цього екрана (панелі, переглядач того самого
        // файла); екран тим часом закрито — запит зникає, і пункт, щойно
        // доданий, закривається разом із ним.
        let target = self.screen_target();
        cx.spawn_in(window, async move |this, cx| {
            let loaded = load.await;
            // Редактор — на екран лише перенесеним (FO-9.2): доти лишається
            // попередній кадр.
            let loaded = match loaded {
                Ok(crate::doclink::LoadedDoc { loaded, mirror, opened, events }) => {
                    let Ok((editor, wait)) = this.update_in(cx, |this, window, cx| {
                        let mut editor = mc_editor::McEditor::open_loaded(loaded, window, cx);
                        this.setup_editor(&mut editor, window, cx);
                        let wait = editor.wrap_done(cx);
                        (editor, wait)
                    }) else {
                        return;
                    };
                    wait.await;
                    Ok((editor, mirror, opened, events))
                }
                Err(err) => Err(err),
            };
            this.update_in(cx, |this, window, cx| {
                match loaded {
                    Ok(_) if !this.still(&target) => drop(request),
                    Ok((editor, mirror, opened, events)) => {
                        // `edit_load_position`: де файл покинули востаннє —
                        // верхній рядок зі зміщення (його пише екран файла),
                        // каретка з рядка й колонки; позиція — з пункту.
                        let pos = if use_pos { opened.pos.clone() } else { None };
                        let mut request = request;
                        // Esc до редактора скасував відкриття (FO-6.2).
                        if !request.typeahead_placed(window) {
                            return;
                        }
                        let OpenRequest { path, screen, at, mark, then, claim, reply, .. } = request;
                        let screen = screen.filter(|id| this.screen_open(*id));
                        let id = this.attach_editor(screen, &path, editor, window, cx);
                        // Пункт тепер має екран: ключ — йому (SO-4.2).
                        if let Some(key) = claim.and_then(EntryClaim::take) {
                            this.bind_entry(id, key, cx);
                        }
                        this.link_document(id, mirror, opened, events, cx);
                        this.place_editor(id, at, pos, mark, false, window, cx);
                        this.opened(id, then, reply, window, cx);
                    }
                    Err(err) if matches!(err.downcast_ref::<mc_vfs::VfsError>(), Some(mc_vfs::VfsError::TooLarge(_))) => this.ask_too_large(request, cx),
                    // Відкриття не вдалось: продовження не викликається.
                    Err(err) => {
                        this.modals.message("Edit", format!("{err}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Налаштування редактора файла з конфігу й ширина переносу до показу
    /// (SPEC instant-open FO-9.1): завіси над текстом більше нема (FO-9.4).
    pub(super) fn setup_editor(&self, editor: &mut mc_editor::McEditor, window: &mut Window, cx: &mut Context<Self>) {
        editor.fake_half_tabs = self.conf.config().editor.fake_half_tabs;
        editor.set_wrap(self.conf.config().editor.wrap, cx);
        editor.set_line_numbers(self.conf.config().editor.line_numbers, cx);
        editor.prepare(window.viewport_size().width, self.file_rows(window), window, cx);
    }

    /// Редактор над реплікою — на екран `screen` (або новий екран) у режимі
    /// редагування; повертає номер екрана.
    pub(super) fn attach_editor(&mut self, screen: Option<u64>, path: &DocPlace, editor: mc_editor::McEditor, window: &mut Window, cx: &mut Context<Self>) -> u64 {
        self.attach_doc(screen, path, Doc::Editor, Box::new(editor), window, cx)
    }

    /// Документ з редактором `editor` — на екран `screen` (або новий екран)
    /// у режимі редагування (SB-2.4): вигляд, що був, чекає F3; повертає
    /// номер екрана.
    pub(super) fn attach_doc(&mut self, screen: Option<u64>, path: &DocPlace, doc: impl FnOnce(Box<mc_editor::McEditor>) -> Doc, mut editor: Box<mc_editor::McEditor>, window: &mut Window, cx: &mut Context<Self>) -> u64 {
        // Уже налаштований редактор налаштування не міняє: та сама ширина —
        // без нового переносу.
        self.setup_editor(&mut editor, window, cx);
        // Рядок стану — наш, а редактор перемальовує лише себе: кожна його
        // зміна (курсор, текст) має перемалювати й нас.
        cx.observe(&editor.editor, |this, _, cx| this.editor_observed(cx)).detach();
        let doc = doc(editor);
        let id = match screen.filter(|id| self.screen_open(*id)) {
            Some(id) => {
                self.activate_screen(id);
                if let Some(file) = self.file_by_id_mut(id) {
                    drop(file.attach(doc));
                }
                self.note_entry_how(id, mc_session::document::EntryHow::Edit, cx);
                id
            }
            None => self.push_screen(Screen::File(Box::new(FileScreen::editing(path, doc)))),
        };
        self.focus_active(window, cx);
        self.editor_observed(cx);
        id
    }

    /// Перший етап над вікном показаного вигляду вікна екрана `id` (SB-2.4,
    /// FO-8.4): вікно переходить у етап, вигляд над ним чекає F3. `false` —
    /// показано вже не вигляд вікна.
    fn stage_over_window(&mut self, id: u64, mut editor: mc_editor::McEditor, token: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.setup_editor(&mut editor, window, cx);
        cx.observe(&editor.editor, |this, _, cx| this.window_tick(cx)).detach();
        cx.observe(&editor.editor, |this, _, cx| this.editor_observed(cx)).detach();
        let Some(file) = self.file_by_id_mut(id) else { return false };
        if file.stage_over_window(Box::new(editor), super::stages::EditStage::new(token)).is_err() {
            return false;
        }
        self.activate_screen(id);
        self.note_entry_how(id, mc_session::document::EntryHow::Edit, cx);
        self.focus_active(window, cx);
        self.editor_observed(cx);
        true
    }

    /// Позиція в редакторі екрана `id`: з запиту, з `filepos` чи жодна;
    /// `mark` — рядки від каретки блоком. `keep_caret` — перехід з перегляду:
    /// каретка лишається своя, якщо її рядок видно.
    #[allow(clippy::too_many_arguments)]
    fn place_editor(
        &mut self,
        id: u64,
        at: Option<At>,
        pos: Option<mc_textfile::FilePos>,
        mark: Option<u32>,
        keep_caret: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Закладки `filepos` — екрану й новому редакторові за будь-якої
        // позиції запиту, як `edit_load_position` MC (`edit.c:475-477`,
        // SS-1.1, R-46).
        if let Some(pos) = &pos
            && let Some(file) = self.file_by_id_mut(id)
        {
            file.saved_bookmarks = pos.bookmarks.clone();
            if let Some(editor) = file.editor_mut() {
                editor.restore_bookmarks(&pos.bookmarks, cx);
            }
        }
        let Some(file) = self.file_by_id(id) else { return };
        let Some((editor, win)) = file.doc_and_win() else { return };
        // Верх — рядок файла чи зміщення у файлі; над вікном першого етапу —
        // його рядок буфера (FS-1.3, R-125). Поза вікном — його край.
        let line_of = |top: Top, cx: &mut Context<Self>| match (top, win) {
            (Top::Line(line), None) => line,
            (Top::Offset(offset), None) => editor.line_of_offset(editor.buffer_offset_of(offset as u64, cx), cx),
            (Top::Line(line), Some(win)) => win.base.map_or(0, |base| u64::from(line).saturating_sub(base) as u32),
            (Top::Offset(offset), Some(win)) => win.point_of(offset as u64).map_or(0, |(row, _)| row),
        };
        let mut caret_line = None;
        match at {
            // Місце у файлі — через вікно, якщо воно є (FS-1.2, R-125).
            Some(At::Caret(place)) => {
                caret_line = Some(place.line_number() as u32);
                self.place_caret(id, place, window, cx);
            }
            Some(At::Top(top)) if keep_caret => {
                let line = line_of(top, cx);
                editor.show_line_at_top_keeping_caret(line, window, cx);
            }
            // Зміщення над вікном — точкою, а не початком рядка буфера (FS-4.8,
            // SS-2.5, R-65).
            Some(At::Top(Top::Offset(offset))) if let Some((row, col)) = win.and_then(|win| win.point_of(offset as u64)) => {
                editor.show_byte_at_top(row, col as u32, window, cx);
            }
            Some(At::Top(top)) => {
                let line = line_of(top, cx);
                editor.show_line_at_top(line, window, cx);
            }
            None => {
                if let Some(pos) = pos
                    && (pos.line > 1 || pos.column > 0 || pos.offset > 0)
                {
                    let top = if pos.offset > 0 { editor.line_of_offset(editor.buffer_offset_of(pos.offset, cx), cx) } else { (pos.line - 1).max(0) as u32 };
                    // Рядок 0 — «невідомий» (писав простий переглядач):
                    // каретка на верхньому рядку.
                    let caret = if pos.line >= 1 { (pos.line - 1) as u32 } else { top };
                    // Верх пише й перегляд того самого екрана, а каретку —
                    // редактор: перегляд, прокручений повз каретку, не
                    // ховає її з екрана.
                    let rows = editor.page_rows(cx).floor() as u32;
                    let top = if caret < top {
                        caret
                    } else if rows > 1 && caret >= top + rows {
                        caret + 1 - rows
                    } else {
                        top
                    };
                    editor.show_line_at_top(top, window, cx);
                    // Колонка `filepos` — знакомісце, як `curs_col` MC (B-125).
                    editor.place_caret_screen(caret, mc_text::column::ScreenCol::new(pos.column.max(0) as usize), window, cx);
                }
            }
        }
        // Блок рядків (`файл#L10-L20`, CS-11.1): рядки — файла. Над вікном
        // першого етапу — етапу, а з підміною — репліці, як
        // `edit_stage_window` (FS-1.4, SS-2.2, R-47); буфер вікна рядків
        // файла не має.
        let windowed = self.file_by_id(id).is_some_and(|file| file.stage().is_some());
        if windowed {
            if let (Some(last), Some(line)) = (mark, caret_line)
                && let Some(stage) = self.file_by_id_mut(id).and_then(FileScreen::stage_mut)
            {
                stage.mark = Some((u64::from(line), last));
            }
        } else if let (Some(last), Some(line)) = (mark, caret_line) {
            // Наступним тактом: редактор щойно ліг на екран.
            cx.defer_in(window, move |this, window, cx| {
                if let Some(editor) = this.file_by_id_mut(id).and_then(FileScreen::editor_mut) {
                    editor.mark_lines(line, last, window, cx);
                    this.editor_observed(cx);
                }
            });
        }
        self.focus_active(window, cx);
    }

    /// Екран `screen` переходить на документ місця `path`: пункт екрана
    /// Opsbox уже перевів на той документ (свій буфер, чий вміст записано
    /// туди, пункт втратив), а редактор бере репліку з відповіді запису
    /// (`Saved.joined`, PT-5.12) без окремого відкриття (SPEC §45.4). Кличе
    /// лише кінець запису екрана (SPEC save-end SE-2.1).
    pub(crate) fn join_document(&mut self, screen: u64, path: mc_vfs::VfsPath, joined: Option<mc_session::OpenedDocument>, window: &mut Window, cx: &mut Context<Self>) {
        if self.file_by_id(screen).is_none() {
            return;
        }
        let mut entry = None;
        // Новий редактор стає там, де стояв старий: каретка (PT-5.12, R-113),
        // місцем у файлі (FS-1.3).
        let caret = match self.caret_place(screen, mc_textfile::place::ColumnUnit::Char, cx) {
            Some(super::Placed::At(place)) => Some(place),
            _ => None,
        };
        if let Some(file) = self.file_by_id_mut(screen) {
            entry = file.entry();
            // Дзеркало старої репліки — геть без закриття: пункт лишається.
            drop(file.detach_doc());
            file.set_key(path.clone());
        }
        self.activate_screen(screen);
        let mut request = OpenRequest::edit(path).screen(screen);
        if let Some(entry) = entry {
            request = request.entry(entry);
        }
        if let Some(caret) = caret {
            request = request.at(At::Caret(caret));
        }
        match joined {
            Some(joined) => {
                let load = Self::load_opened(&request.path, async move { Ok(joined) }, cx);
                self.editor_loading(request, load, false, window, cx);
            }
            None => self.load_editor(request, false, window, cx),
        }
    }
}

/// Місце екрана `id`; екрана нема — документ без імені.
fn file_path(this: &McShell, id: u64) -> DocPlace {
    this.file_by_id(id).map_or(DocPlace::Unnamed, |file| file.path.clone())
}
