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
        if file.is_some_and(|file| file.editor.is_none() && matches!(file.view, Some(FileView::Image(_)))) {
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
        if file.mode != FileMode::View {
            return None;
        }
        match &file.view {
            Some(FileView::Source(state)) => Some(Top::Line(state.top_line(window, cx))),
            Some(FileView::Text(viewer)) => Some(Top::Offset(viewer.top as usize)),
            Some(FileView::Markdown(view)) => Some(Top::Line(view.top_line())),
            Some(FileView::Image(_)) | None => None,
        }
    }

    fn open_edit_now(&mut self, request: OpenRequest, window: &mut Window, cx: &mut Context<Self>) {
        let screen = request.screen.filter(|id| self.screen_open(*id));
        if let Some(id) = screen {
            self.activate_screen(id);
            let Some(file) = self.file_by_id_mut(id) else { return };
            // Редактор уже є — він.
            if file.editor.is_some() {
                let from_view = file.mode == FileMode::View;
                file.mode = FileMode::Edit;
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
            // Вигляд вікна — файл без буфера в таборі: F4 у два етапи (FO-7.1),
            // перший — редактор над тим самим вікном, вигляд лишається
            // (FO-8.4).
            if file.window.is_some() {
                let size = file.window.as_deref().map_or(0, |win| win.size);
                if !request.confirmed && size > self.edit_threshold() {
                    self.ask_too_large(request, cx);
                    return;
                }
                self.edit_from_window(id, request, window, cx);
                return;
            }
            // Вигляд сирців — редактор на тому самому буфері.
            let twin = match &file.view {
                Some(FileView::Source(state)) => state.twin(false, window, cx),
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
        self.load_editor(request, true, window, cx);
    }

    /// F4 з вигляду вікна екрана `id` (FO-7.1, FO-8.4): перший етап —
    /// редактор над буфером того самого вікна, репліка — пунктом екрана.
    fn edit_from_window(&mut self, id: u64, request: OpenRequest, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file_by_id(id) else { return };
        let Some(FileView::Source(view)) = file.view.as_ref() else { return };
        let Some(editor) = view.twin(false, window, cx) else { return };
        let key = file.entry_key();
        let path = file_path(self, id);
        let limit = if request.confirmed { 0 } else { self.edit_threshold() };
        let replica = self.load_document_unparsed(&request.path, key, &self.fallback_codepage(), limit, cx);
        let token = super::stages::next_stage();
        let id = self.attach_stage_editor(Some(id), &path, editor, token, window, cx);
        // `base` — з відкриттям (FO-2.6): номери смуги й підміна чекають його.
        self.window_numbers(id, cx);
        self.window_base(id, cx);
        let OpenRequest { at, mark, then, reply, .. } = request;
        self.place_editor(id, at, None, mark, false, window, cx);
        self.edit_stage_two(replica, token, window, cx);
        self.opened(id, then, reply, window, cx);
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
        editor.prepare(window.viewport_size().width, self.editor_rows(window), window, cx);
    }

    /// Редактор файла — на екран `screen` (або новий екран) у режимі
    /// редагування; повертає номер екрана.
    pub(super) fn attach_editor(&mut self, screen: Option<u64>, path: &DocPlace, editor: mc_editor::McEditor, window: &mut Window, cx: &mut Context<Self>) -> u64 {
        let mut editor = editor;
        // Уже налаштований редактор налаштування не міняє: та сама ширина —
        // без нового переносу.
        self.setup_editor(&mut editor, window, cx);
        // Рядок стану — наш, а редактор перемальовує лише себе: кожна його
        // зміна (курсор, текст) має перемалювати й нас.
        cx.observe(&editor.editor, |this, _, cx| this.editor_observed(cx)).detach();
        let editor = Box::new(editor);
        let id = match screen.filter(|id| self.screen_open(*id)) {
            Some(id) => {
                self.activate_screen(id);
                if let Some(file) = self.file_by_id_mut(id) {
                    file.set_editor(Some(editor));
                    file.set_mode(FileMode::Edit);
                }
                self.note_entry_how(id, mc_session::document::EntryHow::Edit, cx);
                id
            }
            None => self.push_screen(Screen::File(Box::new(FileScreen::editing(path, editor)))),
        };
        self.focus_active(window, cx);
        self.editor_observed(cx);
        id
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
        let Some(editor) = self.file_by_id(id).and_then(|file| file.editor.as_deref()) else { return };
        let line_of = |top: Top, cx: &mut Context<Self>| match top {
            Top::Line(line) => line,
            Top::Offset(offset) => editor.line_of_offset(editor.buffer_offset_of(offset as u64, cx), cx),
        };
        let mut caret_line = None;
        match at {
            Some(At::Caret(pos)) => {
                editor.goto_pos(pos, window, cx);
                caret_line = Some(pos.line());
            }
            Some(At::Top(top)) if keep_caret => {
                let line = line_of(top, cx);
                editor.show_line_at_top_keeping_caret(line, window, cx);
            }
            Some(At::Top(top)) => {
                let line = line_of(top, cx);
                editor.show_line_at_top(line, window, cx);
            }
            None => {
                if let Some(pos) = pos {
                    editor.restore_bookmarks(&pos.bookmarks, cx);
                    if pos.line > 1 || pos.column > 0 || pos.offset > 0 {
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
        }
        // Блок рядків (`файл#L10-L20`, CS-11.1) — наступним тактом: редактор
        // щойно ліг на екран.
        if let (Some(last), Some(line)) = (mark, caret_line) {
            cx.defer_in(window, move |this, window, cx| {
                if let Some(editor) = this.file_by_id_mut(id).and_then(|file| file.editor.as_deref_mut()) {
                    editor.mark_lines(line, last, window, cx);
                    this.editor_observed(cx);
                }
            });
        }
        self.focus_active(window, cx);
    }

    /// Екран документа `id` переходить на документ місця `path`: пункт
    /// екрана Opsbox уже перевів на той документ (свій буфер, чий вміст
    /// записано туди, пункт втратив), а редактор бере репліку з відповіді
    /// запису (`Saved.joined`, PT-5.12) без окремого відкриття (SPEC §45.4).
    pub(crate) fn join_document(&mut self, id: u64, path: mc_vfs::VfsPath, joined: Option<mc_session::OpenedDocument>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(screen) = self.file_id_by_doc(id) else { return };
        let mut entry = None;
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
